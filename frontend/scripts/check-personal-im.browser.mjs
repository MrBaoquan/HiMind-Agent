import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const fixtureRoute = '/__personal_im';
const evidence = resolve(root, process.env.HIMIND_PERSONAL_IM_BROWSER_EVIDENCE
  || '../target/personal-im/browser');
mkdirSync(evidence, { recursive: true });

const checks = [];
const errors = [];
const blockedRequests = [];
const geometry = [];
const ipc = 'plugin:personal-im|pairing';
const chatIpc = 'plugin:personal-im|chat';
const workspaceIpc = 'plugin:personal-im|workspace';
const staged = { instance_id: 'synthetic-instance-a', generation: 1, sender_verified: false };
const verified = { ...staged, sender_verified: true };
const active = { ...verified, generation: 2, active: true, managed_session_id: 'managed:synthetic-weixin-session',
  execution_provider_id: 'personal.claude', execution_provider_health: 'ready' };
const executionProviderCatalog = [
  { provider_id: 'acp.deepseek-harness', label: 'DeepSeek Harness ACP', available: true },
  { provider_id: 'personal.claude', label: 'Claude Code', available: true },
  { provider_id: 'personal.codex', label: 'Codex', available: true },
];
const syntheticQr = { attempt_id: 'synthetic-qr-a', expires_in_seconds: 180, display_payload: 'fixture:synthetic-weixin-qr' };
const syntheticChallenge = 'HiMind fixture-sender-proof-only';

const server = await createServer({
  root,
  cacheDir: resolve(evidence, 'vite-cache'),
  configFile: false,
  plugins: [react(), {
    name: 'personal-im-fixture',
    configureServer(vite) {
      vite.middlewares.use(fixtureRoute, async (_request, response) => {
        response.setHeader('Content-Type', 'text/html');
        response.end(await vite.transformIndexHtml(fixtureRoute,
          '<!doctype html><html lang="zh-CN"><head><meta name="viewport" content="width=device-width, initial-scale=1"><link rel="icon" href="data:,"></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/personal-im.tsx"></script></body></html>'));
      });
    },
  }],
  server: { host: '127.0.0.1', port: 0 },
});

function check(name) {
  checks.push(name);
  console.log('PASS', name);
  const unchanged = JSON.stringify(Object.fromEntries(sources.map(file => [file, sha256(file)]))) === JSON.stringify(initialSourceHashes);
  writeFileSync(resolve(evidence, 'progress.json'), JSON.stringify({ kind: 'browser-fixture-prefix', checks, source_sha256: initialSourceHashes, inputs_unchanged: unchanged, errors, blockedRequests }, null, 2));
  assert.equal(unchanged, true, 'Source changed during the browser scenario');
}

async function createPage(browser, origin, providerCatalog = [], executionProviders = executionProviderCatalog, executionProvidersError = null) {
  const page = await browser.newPage({ viewport: { width: 760, height: 520 } });
  page.setDefaultTimeout(8_000);
  // Vite's cold dependency build is not a product-action latency assertion.
  page.setDefaultNavigationTimeout(120_000);
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/*', route => {
    if (new URL(route.request().url()).origin === origin) return route.continue();
    blockedRequests.push(route.request().url());
    return route.abort();
  });
  await page.addInitScript(({ providerCatalog, executionProviders, executionProvidersError }) => {
    const pairingCommand = 'plugin:personal-im|pairing';
    const chatCommand = 'plugin:personal-im|chat';
    const calls = { [pairingCommand]: [], [chatCommand]: [], ['plugin:personal-im|workspace']: [] };
    const pending = new Map();
    const unknown = [];
    window.personalImFixture = {
      calls,
      currentChatCalls: [],
      workOpenCalls: [],
      currentChat: undefined,
      metadataCalls: [],
      executionProviderCalls: [],
      unknown,
      reply(command, index, value, error) {
        const key = `${command}#${index}`;
        const call = pending.get(key);
        if (!call) throw new Error('Fixture has no pending call ' + key);
        pending.delete(key);
        if (error) call.reject(error);
        else call.resolve(value);
      },
    };
    window.__TAURI_INTERNALS__ = {
      invoke(command, params) {
        if (command === 'plugin:event|emit_to' || command === 'show_main_window') {
          window.personalImFixture.workOpenCalls.push({ command, params });
          return Promise.resolve();
        }
        if (command === 'get_connector_states') return Promise.resolve([]);
        if (command === pairingCommand && params?.action?.operation === 'providers') {
          window.personalImFixture.metadataCalls.push(params.action);
          return Promise.resolve({ providers: providerCatalog });
        }
        if (command === pairingCommand && params?.action?.operation === 'execution_providers') {
          window.personalImFixture.executionProviderCalls.push(params.action);
          return executionProvidersError
            ? Promise.reject(executionProvidersError)
            : Promise.resolve({ execution_providers: executionProviders });
        }
        if (command === chatCommand && params?.action?.operation === 'list') {
          window.personalImFixture.currentChatCalls.push(params.action);
          return Promise.resolve({ sessions: [window.personalImFixture.currentChat ?? {
            session_id: 'managed:synthetic-weixin-session',
            session_suffix: 'weixin-session',
            execution_mode: 'chat_only',
            execution_provider_label: 'Claude Code',
            workspace_label: '未绑定',
            workspace_access: '仅聊天',
          }] });
        }
        if (!Object.hasOwn(calls, command)) {
          unknown.push(command);
          return Promise.reject('UNEXPECTED_FIXTURE_IPC');
        }
        const index = calls[command].push({ command, params }) - 1;
        return new Promise((resolve, reject) => pending.set(`${command}#${index}`, { resolve, reject }));
      },
    };
  }, { providerCatalog, executionProviders, executionProvidersError });
  return page;
}

const panelFor = page => page.getByRole('region', { name: '个人微信', exact: true });
const button = (panel, name) => panel.getByRole('button', { name, exact: true });
const visible = locator => locator.waitFor({ state: 'visible' });
const actionable = locator => locator.click({ trial: true });
const operations = (page, command = ipc) => page.evaluate(
  command => window.personalImFixture.calls[command].map(call => call.params.action.operation), command);

async function actionAt(page, index, command) {
  const lookup = { command, index };
  await page.waitForFunction(({ command, index }) => window.personalImFixture.calls[command].length > index, lookup);
  const entry = await page.evaluate(({ command, index }) => window.personalImFixture.calls[command][index], lookup);
  assert.equal(entry.command, command);
  return entry.params.action;
}

async function waitAction(page, index, action, command = ipc) {
  assert.deepEqual(await actionAt(page, index, command), action);
}

function reply(page, index, value, error, command = ipc) {
  return page.evaluate(({ command, index, value, error }) => window.personalImFixture.reply(command, index, value, error),
    { command, index, value, error });
}

function chatState(overrides = {}) {
  return {
    session: { session_id: active.managed_session_id, execution_mode: 'chat_only' },
    events: [],
    cursor: 'fixture-latest',
    previous_cursor: 'fixture-earlier',
    has_more: false,
    has_previous: false,
    turn_state: { active_turn: '', outcome: '' },
    live: false,
    ...overrides,
  };
}

function chatStateAction(direction = 'latest', cursor) {
  return {
    operation: 'state',
    session_id: active.managed_session_id,
    direction,
    limit: 40,
    ...(cursor === undefined ? {} : { cursor }),
  };
}

async function measure(page, phase) {
  const sizes = await panelFor(page).evaluate(panel => {
    const main = panel.closest('main');
    const rect = element => {
      const { left, right, top, bottom, width, height } = element.getBoundingClientRect();
      return { left, right, top, bottom, width, height };
    };
    return {
      viewport: { width: innerWidth, height: innerHeight },
      documentWidth: document.documentElement.scrollWidth,
      scrollContainer: { clientWidth: main.clientWidth, scrollWidth: main.scrollWidth },
      panel: rect(panel),
      buttons: [...panel.querySelectorAll('button')].map(node => ({
        label: node.textContent.trim(), ...rect(node),
      })),
      qr: panel.querySelector('svg[role=img]') ? rect(panel.querySelector('svg[role=img]')) : null,
    };
  });
  assert.deepEqual(sizes.viewport, { width: 760, height: 520 });
  assert(sizes.documentWidth <= 760 && sizes.scrollContainer.scrollWidth <= sizes.scrollContainer.clientWidth);
  for (const rect of [sizes.panel, ...sizes.buttons, ...(sizes.qr ? [sizes.qr] : [])]) {
    assert(rect.left >= 0 && rect.right <= 760 && rect.width > 0, JSON.stringify(rect));
  }
  geometry.push({ phase, ...sizes });
}

async function pairingScenario(page, url) {
  await page.goto(url);
  await visible(page.getByRole('button', { name: '消息通道', exact: true }));
  assert.deepEqual(await operations(page), []);
  await page.getByRole('button', { name: '消息通道', exact: true }).click();
  await page.getByRole('tab', { name: '个人微信', exact: true }).click();
  const panel = panelFor(page);
  await visible(panel.getByText('正在读取微信账号'));
  await waitAction(page, 0, { operation: 'list' });
  assert.deepEqual(await operations(page), ['list']);
  assert(await button(panel, '扫码连接').isDisabled());
  await reply(page, 0, { instances: [] });
  await visible(panel.getByText('尚未连接个人微信。'));
  await actionable(button(panel, '扫码连接'));
  assert.deepEqual(await operations(page), ['list']);
  check('settings-navigation-mount-only-reads-list');

  await button(panel, '扫码连接').click();
  await waitAction(page, 1, { operation: 'qr_begin' });
  await reply(page, 1, syntheticQr);
  await visible(panel.getByText('请用个人微信扫一扫。'));
  await visible(panel.getByRole('img', { name: '个人微信连接二维码' }));
  await waitAction(page, 2, { operation: 'qr_poll', attempt_id: syntheticQr.attempt_id });
  await reply(page, 2, { state: 'scanned' });
  await visible(panel.getByText('已扫码，请在手机上确认。'));
  await actionable(button(panel, '取消验证'));
  await measure(page, 'qr-scanned');
  await page.screenshot({ path: resolve(evidence, 'qr-scanned-760x520.png') });
  await waitAction(page, 3, { operation: 'qr_poll', attempt_id: syntheticQr.attempt_id });
  await button(panel, '取消验证').click();
  await waitAction(page, 4, { operation: 'qr_cancel', attempt_id: syntheticQr.attempt_id });
  await reply(page, 4, { state: 'cancelled' });
  await visible(panel.getByText('已取消本次验证。'));
  await reply(page, 3, { state: 'staged', instance: staged });
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await visible(panel.getByText('尚未连接个人微信。'));
  assert.equal(await button(panel, '验证发送者').count(), 0);
  assert.equal(await panel.getByRole('img', { name: '个人微信连接二维码' }).count(), 0);
  assert.deepEqual(await operations(page), ['list', 'qr_begin', 'qr_poll', 'qr_poll', 'qr_cancel']);
  check('explicit-qr-scanned-cancelled-and-late-staging-ignored');
}

async function senderScenario(page, url) {
  await page.goto(url + '?section=services&tab=personal-im');
  const panel = panelFor(page);
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [staged] });
  await visible(panel.getByText('等待验证发送者'));
  assert.equal(await button(panel, '启用微信问答').count(), 0);
  assert.deepEqual(await operations(page), ['list']);
  assert(await button(panel, '扫码连接').isDisabled());
  await button(panel, '验证发送者').click();
  await waitAction(page, 1, { operation: 'sender_begin', instance_id: staged.instance_id });
  await reply(page, 1, { attempt_id: 'synthetic-sender-a', challenge: syntheticChallenge });
  await visible(panel.getByText(syntheticChallenge));
  await waitAction(page, 2, { operation: 'sender_poll', attempt_id: 'synthetic-sender-a' });
  await reply(page, 2, undefined, 'WEIXIN_PAIRING_HOST_WIRE_UNAVAILABLE');
  await visible(panel.getByRole('alert').getByText('暂时无法连接微信，请检查网络后重试。'));
  await button(panel, '继续检查').click();
  await waitAction(page, 3, { operation: 'sender_poll', attempt_id: 'synthetic-sender-a' });
  await reply(page, 3, { state: 'sender_verified', instance: verified });
  await visible(panel.getByText('验证完成，可以启用微信问答。'));
  await panel.getByLabel('此微信会话的执行 Provider').selectOption('personal.claude');
  await actionable(button(panel, '启用微信问答'));
  assert.equal(await panel.getByText('已启用', { exact: true }).count(), 0);
  assert.equal(await panel.getByText(syntheticChallenge).count(), 0);
  assert.equal(await button(panel, '验证发送者').count(), 0);
  assert.deepEqual(await operations(page), ['list', 'sender_begin', 'sender_poll', 'sender_poll']);
  assert.deepEqual(await operations(page, chatIpc), []);
  await measure(page, 'sender-verified-disabled');
  await page.screenshot({ path: resolve(evidence, 'verified-disabled-760x520.png') });
  check('staged-account-resumes-challenge-recovers-poll-error-and-stays-disabled');
}

async function senderExpiredScenario(page, url) {
  await page.goto(url + '?section=services&tab=personal-im');
  const panel = panelFor(page);
  const attemptId = 'synthetic-sender-expired-a';
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [staged] });
  await button(panel, '验证发送者').click();
  await waitAction(page, 1, { operation: 'sender_begin', instance_id: staged.instance_id });
  await reply(page, 1, { attempt_id: attemptId, challenge: syntheticChallenge });
  await visible(panel.getByText(syntheticChallenge));
  await waitAction(page, 2, { operation: 'sender_poll', attempt_id: attemptId });
  await reply(page, 2, { state: 'expired' });
  await visible(panel.getByText('本次验证已过期，请重新开始。', { exact: true }));
  assert.equal(await panel.getByRole('img', { name: '个人微信连接二维码' }).count(), 0);
  assert.equal(await button(panel, '启用微信问答').count(), 0);
  assert.equal(await button(panel, '验证发送者').count(), 1);
  assert.deepEqual(await operations(page), ['list', 'sender_begin', 'sender_poll']);
  assert.deepEqual(await operations(page, chatIpc), []);
  await measure(page, 'sender-attempt-expired');
  await page.screenshot({ path: resolve(evidence, 'sender-attempt-expired-760x520.png') });
  check('sender-attempt-expired-renders-without-qr-or-session-actions');
}

async function activationScenario(page, url) {
  await page.goto(url + '?section=services&tab=personal-im');
  const panel = panelFor(page);
  const activate = button(panel, '启用微信问答');
  const activeCodex = { ...active, execution_provider_id: 'personal.codex' };
  const submitted = { operation: 'activate', instance_id: verified.instance_id, generation: verified.generation,
    execution_provider_id: 'personal.codex' };
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [verified] });
  await visible(panel.getByLabel('此微信会话的执行 Provider'));
  assert.equal(await panel.getByRole('option', { name: 'Codex' }).isDisabled(), false);
  await panel.getByLabel('此微信会话的执行 Provider').selectOption('personal.codex');
  assert.deepEqual(await page.evaluate(() => window.personalImFixture.executionProviderCalls), [{ operation: 'execution_providers' }]);
  await visible(panel.getByText('发送者已验证', { exact: true }));
  await visible(panel.getByText('配对、验证发送者并管理个人微信的会话授权。'));
  assert.deepEqual(await operations(page, workspaceIpc), [], 'Viewing pairing must not grant workspace access');
  await actionable(activate);
  assert.deepEqual(await operations(page), ['list']);
  await activate.click();
  await waitAction(page, 1, submitted);
  assert(await activate.isDisabled());
  await reply(page, 1, undefined, 'PERSONAL_IM_ACTIVATION_STALE');
  await visible(panel.getByRole('alert').getByText('微信账号状态已变更，请刷新列表后重试。'));
  assert(await activate.isDisabled());
  assert.equal(await panel.getByText('已启用', { exact: true }).count(), 0);
  await button(panel, '刷新账号').scrollIntoViewIfNeeded();
  await measure(page, 'activation-stale');
  await page.screenshot({ path: resolve(evidence, 'activation-stale-760x520.png') });
  assert.deepEqual(await operations(page), ['list', 'activate']);
  check('activation-is-explicit-and-stale-receipt-requires-refresh');

  await button(panel, '刷新账号').click();
  await waitAction(page, 2, { operation: 'list' });
  assert(await activate.isDisabled());
  await reply(page, 2, { instances: [verified] });
  await actionable(activate);
  assert.equal(await panel.getByRole('alert').count(), 0);
  await activate.click();
  await waitAction(page, 3, submitted);
  await reply(page, 3, { state: 'active', instance: activeCodex });
  await visible(panel.getByText('已启用', { exact: true }));
  await visible(panel.getByText('本会话执行 Provider：Codex（已固定）'));
  await visible(button(panel, '在工作中打开会话'));
  assert.deepEqual(await operations(page, chatIpc), [], 'Activation keeps daily chat in Work');
  assert.equal(await activate.count(), 0);
  assert.equal(await button(panel, '验证发送者').count(), 0);
  assert(await button(panel, '扫码连接').isDisabled());
  assert.deepEqual(await operations(page), ['list', 'activate', 'list', 'activate']);
  await measure(page, 'activation-succeeded');
  await page.screenshot({ path: resolve(evidence, 'activation-succeeded-760x520.png') });
  check('activation-submits-exact-instance-generation-and-shows-active-receipt');

  await page.reload();
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [activeCodex] });
  await visible(panel.getByText('已启用', { exact: true }));
  await visible(panel.getByText('本会话执行 Provider：Codex（已固定）'));
  assert.equal(await activate.count(), 0);
  assert.deepEqual(await operations(page), ['list']);
  check('reopened-activated-account-loads-read-only-status');
}

async function activeProviderHealthScenario(browser, origin, url) {
  const cases = [
    { health: 'ready', provider: 'personal.codex', label: '本会话执行 Provider：Codex（已固定）', pill: '已启用' },
    { health: 'ready', label: '本会话执行 Provider：Claude Code（已固定）', pill: '已启用' },
    { health: 'pin_missing', missingPin: true, label: '此会话没有可验证的执行 Provider 绑定。断开并重新连接后才能安全继续。' },
    { health: 'unavailable', message: '当前不可用。请恢复此会话绑定的 Provider 后刷新。' },
    { health: 'version_drift', message: '本机安装版本已变化。请恢复绑定版本；如需更换 Provider，请重新连接微信。' },
    { health: 'unverifiable', message: '当前无法验证安装身份。请检查 Provider 安装后刷新。' },
  ];
  for (const scenario of cases) {
    const page = await createPage(browser, origin);
    try {
      const instance = {
        ...active,
        managed_session_id: undefined,
        execution_provider_health: scenario.health,
        ...(scenario.provider ? { execution_provider_id: scenario.provider } : {}),
        ...(scenario.missingPin ? { execution_provider_id: undefined } : {}),
      };
      await page.goto(url + '?section=services&tab=personal-im');
      const panel = panelFor(page);
      await waitAction(page, 0, { operation: 'list' });
      await reply(page, 0, { instances: [instance] });
      if (scenario.pill) {
        await visible(panel.getByRole('status').getByText(scenario.pill, { exact: true }));
        await visible(panel.getByRole('status').getByText(scenario.label, { exact: true }));
        assert.equal(await panel.getByRole('alert').count(), 0);
      } else if (scenario.missingPin) {
        await visible(panel.getByRole('status').getByText(scenario.label, { exact: true }));
        await visible(panel.getByRole('status').getByText('执行 Provider 异常', { exact: true }));
      } else {
        await visible(panel.getByRole('alert').getByText(scenario.message));
        await visible(panel.getByText('执行 Provider 异常', { exact: true }));
      }
      assert.equal(await button(panel, '启用微信问答').count(), 0);
      assert.equal(await panel.getByText('已启用', { exact: true }).count(), scenario.pill ? 1 : 0);
      assert.deepEqual(await operations(page), ['list']);
      assert.deepEqual(await operations(page, chatIpc), []);
      const phase = `active-provider-${scenario.health}`;
      await measure(page, phase);
      await page.screenshot({ path: resolve(evidence, `${phase}-760x520.png`) });
      check(`active-provider-health-${scenario.health}-renders-without-fallback`);
    } finally {
      await page.close();
    }
  }
}

async function executionProviderCatalogFailureScenario(browser, origin, url) {
  const page = await createPage(browser, origin, [], executionProviderCatalog, 'PROVIDER_CATALOG_OFFLINE');
  try {
    await page.goto(url);
    const panel = panelFor(page);
    await waitAction(page, 0, { operation: 'list' });
    await reply(page, 0, { instances: [verified] });
    await visible(panel.getByRole('alert').getByText('暂时无法检查本机执行 Provider，请检查安装状态后刷新。'));
    assert.equal(await panel.getByLabel('此微信会话的执行 Provider').isDisabled(), true);
    assert.equal(await button(panel, '启用微信问答').isDisabled(), true);
    await button(panel, '刷新账号').click();
    check('execution-provider-catalog-pin-error-has-safe-reconnect-guidance');
  } finally {
    await page.close();
  }
}

async function activationPinErrorScenario(page, url) {
  await page.goto(url);
  const panel = panelFor(page);
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [verified] });
  await panel.getByLabel('此微信会话的执行 Provider').selectOption('personal.claude');
  const activate = button(panel, '启用微信问答');
  await activate.click();
  await waitAction(page, 1, { operation: 'activate', instance_id: verified.instance_id,
    generation: verified.generation, execution_provider_id: 'personal.claude' });
  await reply(page, 1, undefined, 'PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED');
  await visible(panel.getByRole('alert').getByText('此会话缺少安全的 Provider 安装绑定，请断开微信并重新连接。'));
  assert.equal(await activate.isDisabled(), true);
  assert.equal(await panel.getByText('已启用', { exact: true }).count(), 0);
  check('missing-provider-pin-refuses-activation-with-safe-reconnect-guidance');
}

async function executionProviderEmptyScenario(browser, origin, url) {
  const page = await createPage(browser, origin, [], []);
  try {
    await page.goto(url);
    const panel = panelFor(page);
    await waitAction(page, 0, { operation: 'list' });
    await reply(page, 0, { instances: [verified] });
    await visible(panel.getByRole('alert').getByText('本机没有可用的个人聊天 Provider，无法启用微信问答。'));
    assert.equal(await button(panel, '启用微信问答').isDisabled(), true);
    check('execution-provider-empty-state-blocks-activation');
  } finally {
    await page.close();
  }
}

async function providerAvailabilityMatrixScenario(browser, origin, url) {
  const mixedCatalog = executionProviderCatalog.map(provider => ({
    ...provider,
    available: provider.provider_id !== 'personal.codex',
  }));
  const page = await createPage(browser, origin, [], mixedCatalog);
  try {
    await page.goto(url);
    const panel = panelFor(page);
    const select = panel.getByLabel('此微信会话的执行 Provider');
    const activate = button(panel, '启用微信问答');
    await waitAction(page, 0, { operation: 'list' });
    await reply(page, 0, { instances: [verified] });
    await visible(select);
    await select.selectOption('personal.claude');
    assert.equal(await panel.getByRole('option', { name: 'Codex（当前不可用）' }).isDisabled(), true);
    assert.equal(await panel.getByRole('option', { name: 'DeepSeek Harness ACP' }).isDisabled(), false);
    assert.equal(await activate.isDisabled(), false);
    assert.deepEqual(await operations(page), ['list']);
    assert.deepEqual(await page.evaluate(() => window.personalImFixture.executionProviderCalls), [{ operation: 'execution_providers' }]);
    await measure(page, 'codex-unavailable-with-claude-available');
    await page.screenshot({ path: resolve(evidence, 'codex-unavailable-with-claude-available-760x520.png') });
    check('provider-availability-matrix-disables-only-unavailable-codex');
  } finally {
    await page.close();
  }
}

async function workEntryScenario(page, url) {
  await page.goto(url + '?section=services&tab=personal-im');
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [active] });
  const panel = panelFor(page);
  await button(panel, '在工作中打开会话').click();
  await page.waitForFunction(() => window.personalImFixture.workOpenCalls.length === 2);
  const calls = await page.evaluate(() => window.personalImFixture.workOpenCalls);
  assert.equal(calls[0].command, 'plugin:event|emit_to');
  assert.equal(calls[0].params.target.label, 'main');
  assert.equal(calls[0].params.event, 'himind:personal-chat-navigate');
  assert.deepEqual(calls[0].params.payload, { instanceId: active.instance_id, generation: active.generation });
  assert.equal(calls[1].command, 'show_main_window');
  assert.deepEqual(await operations(page, chatIpc), []);
  assert.equal(await panel.getByRole('region', { name: '个人微信会话', exact: true }).count(), 0);
  check('settings-work-entry-preserves-instance-generation-and-does-not-read-chat');
}

async function conversationScenario(page, url) {
  // Chat moved to Work; keep this original transport/receipt regression isolated.
  await page.goto(url + '?chat=component');
  const panel = panelFor(page);
  const conversation = panel.getByRole('region', { name: '个人微信会话' });
  const field = conversation.getByRole('textbox', { name: '消息' });
  const draft = '这是同一个桌面与微信会话';
  const turnId = 'fixture-shared-turn';
  const sessionId = active.managed_session_id;
  const readLatest = chatStateAction();
  const readAfter = chatStateAction('after', 'fixture-latest');
  const transcript = conversation.getByRole('list', { name: '会话消息' });
  const event = (sequence, event_type, content) => ({ sequence, event: { event_type, payload: { content } } });

  await waitAction(page, 0, readLatest, chatIpc);
  await reply(page, 0, undefined, 'PERSONAL_CHAT_SESSION_UNAVAILABLE', chatIpc);
  await visible(conversation.getByRole('alert').getByText('个人会话暂不可用。请刷新会话。'));
  assert(await button(conversation, '发送消息').isDisabled());
  await button(conversation, '刷新会话').click();
  await waitAction(page, 1, readLatest, chatIpc);
  const newer = event(4, 'message.assistant', '较新的回执');
  await reply(page, 1, chatState({ events: [newer], has_previous: true }), undefined, chatIpc);
  await visible(transcript.getByText('较新的回执'));
  await button(conversation, '加载更早消息').click();
  await waitAction(page, 2, chatStateAction('before', 'fixture-earlier'), chatIpc);
  await reply(page, 2, chatState({ events: [event(1, 'message.user', '较早的微信消息'), newer] }), undefined, chatIpc);
  await visible(transcript.getByText('较早的微信消息'));
  assert.deepEqual(await transcript.getByRole('listitem').allTextContents(), ['你较早的微信消息', 'HiMind较新的回执']);
  check('conversation-loads-after-route-refresh-and-merges-history-in-order');

  await field.fill(draft);
  assert(await button(conversation, '读取当前微信会话').isDisabled());
  await button(conversation, '发送消息').click();
  const send = await actionAt(page, 3, chatIpc);
  assert.match(send.request_id, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i);
  assert.deepEqual(send, { operation: 'text_send', session_id: sessionId, request_id: send.request_id, content: draft });
  await reply(page, 3, undefined, 'FIXTURE_AMBIGUOUS', chatIpc);
  await waitAction(page, 4, readAfter, chatIpc);
  await reply(page, 4, chatState(), undefined, chatIpc);
  await visible(conversation.getByRole('alert').getByText('发送状态待确认，可再次检查。'));
  assert(await field.isDisabled());
  await button(conversation, '检查发送结果').click();
  await waitAction(page, 5, send, chatIpc);
  await reply(page, 5, { session_id: sessionId, accepted: true, request_id: send.request_id }, undefined, chatIpc);
  await waitAction(page, 6, readAfter, chatIpc);
  await reply(page, 6, chatState({
    cursor: 'fixture-running',
    events: [event(6, 'message.user', draft)],
    turn_state: { active_turn: turnId, outcome: '' },
    live: true,
  }), undefined, chatIpc);
  await visible(transcript.getByText(draft));
  assert.equal(await field.inputValue(), '');
  assert(await button(conversation, '发送消息').isDisabled());
  await visible(conversation.getByRole('status').getByText('正在回复'));
  check('conversation-unknown-send-recovers-with-exact-shared-request');

  await button(conversation, '停止回复').click();
  await waitAction(page, 7, { operation: 'interrupt', session_id: sessionId, expected_turn_id: turnId }, chatIpc);
  await reply(page, 7, { session_id: sessionId, turn_id: turnId, accepted: true }, undefined, chatIpc);
  await waitAction(page, 8, chatStateAction('after', 'fixture-running'), chatIpc);
  await reply(page, 8, chatState({ cursor: 'fixture-stopped', turn_state: { active_turn: '', outcome: 'turn.canceled' } }), undefined, chatIpc);
  await visible(conversation.getByRole('status').getByText('已停止回复'));
  assert.equal(await button(conversation, '停止回复').count(), 0);
  await conversation.getByRole('status').scrollIntoViewIfNeeded();
  await measure(page, 'conversation-interrupted');
  await page.screenshot({ path: resolve(evidence, 'conversation-interrupted-760x520.png') });
  assert.deepEqual(await operations(page), [], 'Standalone chat does not read pairing configuration');
  check('conversation-interrupt-targets-exact-live-turn');

  const nextSession = 'managed:synthetic-deepseek-session';
  await page.evaluate(session_id => {
    window.personalImFixture.currentChat = {
      session_id, session_suffix: '123456789abc', execution_mode: 'chat_only',
      execution_provider_label: 'DeepSeek Harness ACP',
      workspace_label: 'positive-total', workspace_access: '仅写入候选副本',
    };
  }, nextSession);
  await button(conversation, '读取当前微信会话').click();
  await waitAction(page, 9, { ...readLatest, session_id: nextSession }, chatIpc);
  await reply(page, 9, chatState({
    session: { session_id: nextSession, execution_mode: 'chat_only' },
    events: [event(1, 'message.user', '新的微信会话')],
  }), undefined, chatIpc);
  await visible(conversation.getByText('DeepSeek Harness ACP · 123456789abc · positive-total · 仅写入候选副本', { exact: true }));
  await visible(transcript.getByText('新的微信会话', { exact: true }));
  assert.equal(await transcript.getByText(draft, { exact: true }).count(), 0);
  assert.deepEqual(await page.evaluate(() => window.personalImFixture.currentChatCalls), [
    { operation: 'list', instance_id: active.instance_id, generation: active.generation },
    { operation: 'list', instance_id: active.instance_id, generation: active.generation },
  ]);
  await measure(page, 'conversation-current-weixin-selection');
  await conversation.screenshot({ path: resolve(evidence, 'conversation-current-weixin-selection.png') });
  check('conversation-refresh-follows-phone-selection-with-exact-route-and-isolated-history');
}

async function listErrorScenario(page, url) {
  await page.goto(url + '?section=services&tab=personal-im');
  const panel = panelFor(page);
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, undefined, 'WEIXIN_PAIRING_HOST_STORE_FAILED');
  await visible(panel.getByRole('alert').getByText('暂时无法完成个人微信设置，请稍后重试。'));
  assert(await button(panel, '扫码连接').isDisabled());
  assert.equal(await panel.getByText('尚未连接个人微信。').count(), 0);
  await button(panel, '刷新账号').click();
  await waitAction(page, 1, { operation: 'list' });
  await reply(page, 1, { instances: [] });
  await visible(panel.getByText('尚未连接个人微信。'));
  await actionable(button(panel, '扫码连接'));
  assert.equal(await panel.getByRole('alert').count(), 0);
  assert.deepEqual(await operations(page), ['list', 'list']);
  check('list-failure-blocks-pairing-until-explicit-refresh-succeeds');
}

async function receiveHealthScenario(page, url) {
  await page.goto(url + '?section=services&tab=personal-im');
  const panel = panelFor(page);
  const refresh = button(panel, '刷新账号');
  const instance = { ...active };
  const firstSuccessAt = 1_760_000_000;
  const failedAt = firstSuccessAt + 10;
  const recoveredAt = failedAt + 10;

  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [instance] });
  await visible(panel.getByText('等待首次收件检查。', { exact: true }));

  await refresh.click();
  await waitAction(page, 1, { operation: 'list' });
  await reply(page, 1, { instances: [{
    ...instance,
    receive_health: { last_success_at: firstSuccessAt, last_failure_at: failedAt, retry_at: failedAt + 5 },
  }] });
  await visible(panel.getByText('暂时无法检查微信消息，正在自动重试。', { exact: true }));
  await visible(panel.getByText(/^最近失败 /));
  assert.equal(await panel.getByText('需要重新连接', { exact: true }).count(), 0);
  await panel.getByRole('status', { name: '微信收件状态', exact: true }).scrollIntoViewIfNeeded();
  await page.screenshot({ path: resolve(evidence, 'receive-health-retrying.png') });

  await refresh.click();
  await waitAction(page, 2, { operation: 'list' });
  await reply(page, 2, { instances: [{
    ...instance,
    receive_health: { last_success_at: recoveredAt, last_failure_at: failedAt, retry_at: null },
  }] });
  await visible(panel.getByText('微信收件检查正常。', { exact: true }));
  await visible(panel.getByText(/^最近成功 /));
  await visible(panel.getByText(/^最近失败 /));
  await panel.getByRole('status', { name: '微信收件状态', exact: true }).scrollIntoViewIfNeeded();
  await page.screenshot({ path: resolve(evidence, 'receive-health-recovered.png') });

  await refresh.click();
  await waitAction(page, 3, { operation: 'list' });
  await reply(page, 3, { instances: [{
    ...instance,
    active: false,
    reconnect_required: true,
    receive_health: { last_success_at: recoveredAt, last_failure_at: failedAt, retry_at: null },
  }] });
  await visible(panel.getByText('需要重新连接', { exact: true }));
  assert.equal(await panel.getByText('微信收件检查正常。', { exact: true }).count(), 0);
  assert.deepEqual(await operations(page), ['list', 'list', 'list', 'list']);
  check('weixin-receive-health-refresh-shows-retry-recovery-and-reconnect');
}

function disconnectUi(page) {
  const panel = panelFor(page);
  const confirmation = panel.getByRole('group', { name: '断开微信确认', exact: true });
  return {
    panel,
    confirmation,
    disconnect: button(panel, '断开微信'),
    confirm: button(confirmation, '确认断开'),
    cancel: button(confirmation, '取消'),
    refresh: button(panel, '刷新账号'),
    chat: panel.getByRole('button', { name: '在工作中打开会话', exact: true }),
  };
}

function disconnectAction(instance) {
  return { operation: 'disconnect', instance_id: instance.instance_id, generation: instance.generation };
}

async function mountDisconnectScenario(page, url, instance) {
  await page.goto(url + '?section=services&tab=personal-im');
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [instance] });
  const ui = disconnectUi(page);
  await actionable(ui.disconnect);
  assert.deepEqual(await operations(page), ['list']);
  await visible(ui.chat);
  assert.deepEqual(await operations(page, chatIpc), [], 'Settings must not mount or read daily chat');
  return ui;
}

async function disconnectScenario(page, url) {
  const ui = await mountDisconnectScenario(page, url, active);
  await ui.disconnect.click();
  await visible(ui.confirmation);
  await actionable(ui.confirm);
  assert.deepEqual(await operations(page), ['list']);
  await ui.cancel.click();
  await ui.confirmation.waitFor({ state: 'hidden' });
  await actionable(ui.disconnect);
  assert.deepEqual(await operations(page), ['list']);
  await visible(ui.panel.getByText('已启用', { exact: true }));
  check('disconnect-cancel-keeps-active-route-without-ipc');

  await ui.disconnect.click();
  await ui.confirm.scrollIntoViewIfNeeded();
  await measure(page, 'disconnect-confirmation');
  await page.screenshot({ path: resolve(evidence, 'disconnect-confirmation-760x520.png') });
  await ui.confirm.click();
  await waitAction(page, 1, disconnectAction(active));
  await visible(ui.chat);
  await reply(page, 1, { state: 'disconnected', instance_id: active.instance_id });
  await visible(ui.panel.getByText('尚未连接个人微信。'));
  await actionable(button(ui.panel, '扫码连接'));
  assert.equal(await ui.chat.count(), 0);
  assert.equal(await ui.disconnect.count(), 0);
  assert.deepEqual(await operations(page), ['list', 'disconnect']);
  await measure(page, 'disconnect-completed');
  await page.screenshot({ path: resolve(evidence, 'disconnect-completed-760x520.png') });
  check('disconnect-confirmation-submits-exact-generation-and-clears-verified-row');
}

async function disconnectRecoveryScenario(page, url) {
  const ui = await mountDisconnectScenario(page, url, active);
  await ui.disconnect.click();
  await ui.confirm.click();
  await waitAction(page, 1, disconnectAction(active));
  await reply(page, 1, undefined, 'PERSONAL_IM_DISCONNECT_STALE');
  await visible(ui.panel.getByRole('alert').getByText('微信账号状态已变更，请刷新列表后重试。'));
  assert(await ui.disconnect.isDisabled());
  await visible(ui.chat);
  await ui.refresh.click();
  await waitAction(page, 2, { operation: 'list' });
  const refreshed = { ...active, generation: 3 };
  await reply(page, 2, { instances: [refreshed] });
  await actionable(ui.disconnect);
  assert.equal(await ui.panel.getByRole('alert').count(), 0);
  await ui.disconnect.click();
  await ui.confirm.click();
  await waitAction(page, 3, disconnectAction(refreshed));
  await reply(page, 3, { state: 'disconnected', instance_id: 'synthetic-instance-other' });
  await visible(ui.panel.getByRole('alert').getByText('暂时无法确认断开结果。请刷新账号后重试。'));
  assert(await ui.disconnect.isDisabled());
  await visible(ui.chat);
  await ui.refresh.scrollIntoViewIfNeeded();
  await measure(page, 'disconnect-receipt-unknown');
  await page.screenshot({ path: resolve(evidence, 'disconnect-receipt-unknown-760x520.png') });
  assert.deepEqual(await operations(page), ['list', 'disconnect', 'list', 'disconnect']);
  await ui.refresh.click();
  await waitAction(page, 4, { operation: 'list' });
  await reply(page, 4, { instances: [] });
  await visible(ui.panel.getByText('尚未连接个人微信。'));
  assert.equal(await ui.panel.getByRole('alert').count(), 0);
  assert.deepEqual(await operations(page), ['list', 'disconnect', 'list', 'disconnect', 'list']);
  check('disconnect-stale-and-unconfirmed-results-require-current-account-refresh');
}

async function reconnectRequiredScenario(page, url) {
  const configured = { ...active, active: false, reconnect_required: true };
  const ui = await mountDisconnectScenario(page, url, configured);
  const status = ui.panel.getByText('需要重新连接', { exact: true });
  await visible(status);
  assert.equal(await ui.panel.getByText('已启用', { exact: true }).count(), 0);
  assert.equal(await button(ui.panel, '启用微信问答').count(), 0);
  assert.equal(await button(ui.panel, '验证发送者').count(), 0);
  assert.deepEqual(await operations(page), ['list']);
  await status.scrollIntoViewIfNeeded();
  await measure(page, 'configured-reconnect-required');
  await page.screenshot({ path: resolve(evidence, 'configured-reconnect-required-760x520.png') });
  check('configured-account-with-expired-credentials-shows-reconnect-required');
}

const settingsFixture = {
  schema_version: 1,
  provider_id: 'fixture.loopback',
  display_name: 'Fixture Loopback',
  setup: {
    kind: 'form',
    fields: [
      { key: 'label', label: 'Fixture label', required: true, field: { kind: 'text', max_chars: 20 } },
      { key: 'receipt', label: 'Fixture receipt', required: true, field: { kind: 'choice', options: [{ value: 'local', label: 'Local fixture' }] } },
    ],
  },
};

async function settingsProviderScenario(browser, origin) {
  const page = await createPage(browser, origin, [settingsFixture]);
  try {
    await page.goto(origin + fixtureRoute);
    await page.getByRole('button', { name: '消息通道', exact: true }).click();
    await page.getByRole('tab', { name: '个人微信', exact: true }).click();
    await waitAction(page, 0, { operation: 'list' });
    await reply(page, 0, { instances: [] });
    await visible(page.getByText('Fixture Loopback', { exact: true }));
    assert.equal(await page.getByLabel('Fixture label').isDisabled(), true);
    assert.equal(await page.getByRole('option', { name: 'Local fixture' }).count(), 1);
    assert.deepEqual(await page.evaluate(() => window.personalImFixture.metadataCalls), [{ operation: 'providers' }]);
    assert.deepEqual(await operations(page), ['list']);
    check('registered-provider-config-controls-are-read-only-without-connection');
  } finally {
    await page.close();
  }
}

async function workspaceGrantScenario(page, url) {
  const instance = { ...active, managed_session_id: null, respond_permission: { enabled: false, revision: 1 } };
  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText: async text => { window.fixtureClipboardText = text; } },
    });
  });
  await page.goto(url + '?section=services&tab=personal-im');
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [instance] });
  const panel = panelFor(page);
  const entry = panel.getByText('管理工作区授权', { exact: true });
  await visible(entry);
  assert.deepEqual(await operations(page, workspaceIpc), []);
  await entry.click();
  const region = panel.getByRole('region', { name: '工作区授权', exact: true });
  const target = { instance_id: instance.instance_id, generation: instance.generation };
  const choice = { project_id: 'fixture-project', workspace_id: 'fixture-workspace', label: '验收 · 资料' };
  const catalog = { choices: [choice], grants: [], allowed_operations: ['read_only'] };
  const expiresAt = Math.floor(Date.now() / 1000) + 3600;
  const preview = { workspace_label: choice.label, canonical_root: 'C:/Users/fixture/Documents/资料',
    access: 'read_only', expires_at: expiresAt };
  const grant = { grant_id: 'workspace-grant-' + 'a'.repeat(32), revision: 1, workspace_label: choice.label,
    access: 'read_only', expires_at: expiresAt };
  const showPreview = async (request, previewId) => {
    await button(region, '预览授权').click();
    await waitAction(page, request, { operation: 'preview', ...target, project_id: choice.project_id,
      workspace_id: choice.workspace_id, access: 'read_only', duration_seconds: 3600 }, workspaceIpc);
    await reply(page, request, { ...preview, preview_id: previewId }, undefined, workspaceIpc);
    await visible(region.getByText(preview.canonical_root, { exact: true }));
  };
  await waitAction(page, 0, { operation: 'list', ...target }, workspaceIpc);
  await reply(page, 0, catalog, undefined, workspaceIpc);
  await visible(region.getByText('尚未授权工作区。'));
  await region.getByLabel('工作区', { exact: true }).selectOption({ label: choice.label });
  assert.equal(await button(region, '预览授权').isDisabled(), true);
  await region.getByLabel('权限范围', { exact: true }).selectOption('read_only');
  await showPreview(1, 'preview-cancel');
  await button(region, '取消').click();
  await page.waitForFunction(() => document.activeElement?.textContent?.trim() === '预览授权');
  assert.deepEqual(await operations(page, workspaceIpc), ['list', 'preview']);
  check('workspace-grant-preview-displays-real-path-and-cancel-does-not-authorize');

  await showPreview(2, 'preview-stale');
  await button(region, '确认授权').click();
  await waitAction(page, 3, { operation: 'confirm', ...target, preview_id: 'preview-stale' }, workspaceIpc);
  await reply(page, 3, null, 'PERSONAL_IM_WORKSPACE_PREVIEW_STALE', workspaceIpc);
  await visible(region.getByRole('alert').getByText('预览已失效，请重新预览。'));
  await showPreview(4, 'preview-live');
  await page.screenshot({ path: resolve(evidence, 'workspace-authorization-preview.png') });
  await button(region, '确认授权').click();
  await waitAction(page, 5, { operation: 'confirm', ...target, preview_id: 'preview-live' }, workspaceIpc);
  await reply(page, 5, grant, undefined, workspaceIpc);
  await waitAction(page, 6, { operation: 'list', ...target }, workspaceIpc);
  await reply(page, 6, { ...catalog, grants: [grant] }, undefined, workspaceIpc);
  const revoke = region.getByRole('button', { name: '撤销 ' + choice.label + ' 的授权', exact: true });
  await visible(revoke);
  check('workspace-grant-stale-preview-requires-renewal-and-confirmation-reloads-list');

  const indexCommand = region.getByRole('textbox', { name: choice.label + '的微信索引命令', exact: true });
  const checkCommand = region.getByRole('textbox', { name: choice.label + '的微信目录检查命令', exact: true });
  assert.equal(await indexCommand.inputValue(), '/index ' + grant.grant_id);
  assert.equal(await checkCommand.count(), 0);
  await button(panel, '允许微信回答待办提问').click();
  const prompt = page.getByRole('dialog', { name: '允许微信回答待办提问？', exact: true });
  await button(prompt, '确认允许').click();
  await waitAction(page, 1, { operation: 'set_control', ...target, control: 'respond', expected_revision: 1, enabled: true });
  await reply(page, 1, { ...target, permission: { enabled: true, revision: 2 } });
  await visible(checkCommand);
  assert.equal(await checkCommand.inputValue(), '/check ' + grant.grant_id);
  const copyCheck = region.getByRole('button', { name: choice.label + '的复制目录检查命令', exact: true });
  await copyCheck.click();
  await visible(region.getByText('已复制目录检查命令。', { exact: true }));
  assert.equal(await page.evaluate(() => window.fixtureClipboardText), '/check ' + grant.grant_id);
  await page.screenshot({ path: resolve(evidence, 'workspace-check-command.png') });
  await measure(page, 'workspace-check-command');
  await button(panel, '撤销微信回答权限').click();
  await waitAction(page, 2, { operation: 'set_control', ...target, control: 'respond', expected_revision: 2, enabled: false });
  await reply(page, 2, { ...target, permission: { enabled: false, revision: 3 } });
  await checkCommand.waitFor({ state: 'detached' });
  assert.equal(await indexCommand.inputValue(), '/index ' + grant.grant_id);
  check('workspace-check-copy-requires-enabled-answer-permission-and-preserves-index');

  await revoke.click();
  await button(region, '取消').click();
  await revoke.click();
  await button(region, '确认撤销').click();
  await waitAction(page, 7, { operation: 'revoke', ...target, grant_id: grant.grant_id,
    revision: grant.revision }, workspaceIpc);
  await reply(page, 7, { revoked: true }, undefined, workspaceIpc);
  await waitAction(page, 8, { operation: 'list', ...target }, workspaceIpc);
  await reply(page, 8, catalog, undefined, workspaceIpc);
  await visible(region.getByText('尚未授权工作区。'));
  await button(panel, '断开微信').click();
  assert.equal(await entry.count(), 0);
  check('workspace-grant-revokes-exact-revision-and-disconnect-closes-controls');
}

async function controlPermissionScenario(page, url) {
  const target = { instance_id: active.instance_id, generation: active.generation };
  await page.goto(url + '?section=services&tab=personal-im');
  await waitAction(page, 0, { operation: 'list' });
  await reply(page, 0, { instances: [{
    ...active, managed_session_id: null,
    respond_permission: { enabled: false, revision: 0 },
    interrupt_permission: { enabled: false, revision: 0 },
  }] });
  const panel = panelFor(page);
  const allow = button(panel, '允许微信回答待办提问');
  const revoke = button(panel, '撤销微信回答权限');
  const stop = button(panel, '允许微信停止对话轮次');
  const dialog = page.getByRole('dialog', { name: '允许微信回答待办提问？', exact: true });
  await allow.click();
  await button(dialog, '取消').click();
  assert.deepEqual(await operations(page), ['list']);
  await allow.click();
  await button(dialog, '确认允许').click();
  await waitAction(page, 1, {
    operation: 'set_control', ...target, control: 'respond', expected_revision: 0, enabled: true,
  });
  await reply(page, 1, { ...target, permission: { enabled: true, revision: 1 } });
  await visible(revoke);
  await visible(stop);
  await page.screenshot({ path: resolve(evidence, 'independent-wechat-permissions.png') });
  await measure(page, 'independent-wechat-permissions');
  await revoke.click();
  await waitAction(page, 2, {
    operation: 'set_control', ...target, control: 'respond', expected_revision: 1, enabled: false,
  });
  await reply(page, 2, { ...target, permission: { enabled: false, revision: 2 } });
  await visible(allow);
  await visible(stop);
  check('respond-grant-confirmation-cancel-cas-revocation-and-independent-stop');
}

const sha256 = file => createHash('sha256').update(readFileSync(resolve(root, file))).digest('hex');
const sources = [
  'scripts/check-personal-im.browser.mjs', 'scripts/fixtures/personal-im.tsx',
  'src/components/PersonalImPanel.tsx', 'src/components/PersonalImPanel.css', 'src/components/PersonalImChat.tsx', 'src/services/personalIm.ts', 'src/services/personalChat.ts',
  'src/components/PersonalImWorkspaceGrants.tsx', 'src/components/ChannelSettingsFields.tsx', 'src/components/SettingsWindow.tsx', 'src/pages/SettingsPage.tsx', 'src/settingsModel.ts',
  'src/settingsRoutes.ts', 'src/settingsCatalog.ts', 'src/work/personalChatNavigation.ts',
  'styles.css', 'package-lock.json',
];
const initialSourceHashes = Object.fromEntries(sources.map(file => [file, sha256(file)]));
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE
      ? { executablePath: process.env.CHROMIUM_EXECUTABLE }
      : { channel: 'msedge' }),
  });
  const origin = 'http://127.0.0.1:' + server.httpServer.address().port;
  const runPageScenario = async scenario => {
    const page = await createPage(browser, origin);
    try {
      await scenario(page, origin + fixtureRoute);
      assert.deepEqual(await page.evaluate(() => window.personalImFixture.unknown), []);
    } catch (error) {
      await page.screenshot({ path: resolve(evidence, 'failed.png') }).catch(() => {});
      throw error;
    } finally {
      await page.close();
    }
  };
  const scenarioRunners = {
    pairing: () => runPageScenario(pairingScenario),
    sender: () => runPageScenario(senderScenario),
    'sender-expired': () => runPageScenario(senderExpiredScenario),
    activation: () => runPageScenario(activationScenario),
    conversation: () => runPageScenario(conversationScenario),
    'work-entry': () => runPageScenario(workEntryScenario),
    'list-error': () => runPageScenario(listErrorScenario),
    'receive-health': () => runPageScenario(receiveHealthScenario),
    disconnect: () => runPageScenario(disconnectScenario),
    'disconnect-recovery': () => runPageScenario(disconnectRecoveryScenario),
    'reconnect-required': () => runPageScenario(reconnectRequiredScenario),
    'workspace-grant': () => runPageScenario(workspaceGrantScenario),
    'control-permission': () => runPageScenario(controlPermissionScenario),
    'active-provider-health': () => activeProviderHealthScenario(browser, origin, origin + fixtureRoute),
    'execution-provider-empty': () => executionProviderEmptyScenario(browser, origin, origin + fixtureRoute + '?section=services&tab=personal-im'),
    'provider-availability': () => providerAvailabilityMatrixScenario(browser, origin, origin + fixtureRoute + '?section=services&tab=personal-im'),
    'provider-catalog-failure': () => executionProviderCatalogFailureScenario(browser, origin, origin + fixtureRoute + '?section=services&tab=personal-im'),
    'activation-pin-error': async () => {
      const page = await createPage(browser, origin);
      try {
        await activationPinErrorScenario(page, origin + fixtureRoute + '?section=services&tab=personal-im');
        assert.deepEqual(await page.evaluate(() => window.personalImFixture.unknown), []);
      } finally {
        await page.close();
      }
    },
    'settings-provider': () => settingsProviderScenario(browser, origin),
  };
  const rawScenarioSelection = process.env.HIMIND_PERSONAL_IM_BROWSER_SCENARIOS?.trim();
  const selectedScenarios = rawScenarioSelection
    ? rawScenarioSelection.split(',').map(name => name.trim()).filter(Boolean)
    : Object.keys(scenarioRunners);
  assert(selectedScenarios.length > 0, 'Scenario selection must not be empty');
  assert.equal(new Set(selectedScenarios).size, selectedScenarios.length, 'Scenario selection contains duplicates');
  const unknownScenarios = selectedScenarios.filter(name => !Object.hasOwn(scenarioRunners, name));
  assert.deepEqual(unknownScenarios, [], 'Unknown Personal IM browser scenario');
  for (const name of selectedScenarios) await scenarioRunners[name]();
  assert.deepEqual(errors, []);
  assert.deepEqual(blockedRequests, []);
  assert.deepEqual(Object.fromEntries(sources.map(file => [file, sha256(file)])), initialSourceHashes);
  if (!rawScenarioSelection) check('no-horizontal-overflow-in-760x520-settings-shell');
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({
    kind: 'browser-fixture-only',
    browser: browser.version(),
    recorded_at: new Date().toISOString(),
    scenario_selection: selectedScenarios,
    checks,
    geometry,
    errors,
    blockedRequests,
    source_sha256: initialSourceHashes,
  }, null, 2) + '\n');
  console.log('personal IM browser fixture: ' + checks.length + ' checks passed');
} finally {
  await browser?.close();
  await server.close();
}
