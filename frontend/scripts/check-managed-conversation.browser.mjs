import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer as createHttpServer } from 'node:http';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { executorTrigger, permissionMenu, permissionTrigger, selectExecutor, selectPermission, sessionAction, showOpenCodeConfig, showSessionDetails, waitForSessionFocus } from './fixtures/conversation-controls.mjs';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.MANAGED_CONVERSATION_EVIDENCE || resolve(root, '../target/managed-conversation-browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false, plugins: [react(), { name: 'managed-conversation-fixture', configureServer(vite) { vite.middlewares.use('/__conversation', async (_request, response) => { response.setHeader('Content-Type', 'text/html'); response.end(await vite.transformIndexHtml('/__conversation', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>')); }); } }], server: { host: '127.0.0.1', port: 0, hmr: false } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
let previewRequests = 0;
const previewServer = createHttpServer((request, response) => {
  const name = request.url === '/project' ? '项目详情' : '项目列表';
  response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
  response.end('<!doctype html><h1>' + name + '</h1><p>本地开发服务器</p>');
  previewRequests++;
});
await new Promise((resolve, reject) => previewServer.once('error', reject).listen(0, '127.0.0.1', resolve));
const previewHost = '127.0.0.1:' + previewServer.address().port;
const errors = [];
const composerModelCases = [];
const nativeAccessCases = [];
const nativeAccessGeometry = [];
const existingCreationGeometry = [];
const executorRecordCases = [];
const instanceSelectionCases = [];
async function prepareConversation(page) {
  const executor = executorTrigger(page);
  if (!await executor.isVisible()) await page.getByRole('button', { name: '新建对话', exact: true }).click();
  if (await executor.getAttribute('aria-description') === 'OpenCode') {
    await showOpenCodeConfig(page);
  } else {
    if (!await page.locator('.is-executor[open]').count()) await executor.click();
  }
  await page.getByRole('button', { name: '建立会话', exact: true }).click();
}
async function waitForSettingsLayout(page) {
  await page.waitForFunction(() => {
    const conversation = document.querySelector('.workspace-conversations');
    const settings = document.querySelector('.workspace-conversation-settings, .workspace-conversations-create');
    if (!conversation || !settings) return false;
    const width = conversation.getBoundingClientRect().width;
    const history = conversation.querySelector('.workspace-conversations-body > .panel-splitter + .workspace-conversation-stage')
      ? conversation.querySelector('.workspace-conversations-list').getBoundingClientRect().width : 0;
    const sessionSettings = settings.getAttribute('aria-label') === '会话详情'
      || settings.querySelector('h3')?.textContent === '会话详情';
    const drawer = settings.closest('dialog:modal');
    const expectsDrawer = width < 900 || sessionSettings && width - history < 800;
    return Boolean(drawer) === expectsDrawer && (!drawer || Math.abs(drawer.getBoundingClientRect().height - innerHeight) <= 1);
  });
}
async function attachmentButton(page, name) {
  const attachment = page.locator('.workspace-conversation-attachments');
  if (await attachment.getAttribute('open') === null) await attachment.locator('summary').click();
  return attachment.getByRole('button', { name, exact: true });
}
async function composerBounds(button) {
  return button.evaluate(element => {
    const read = el => {
      const { left, right, top, bottom } = el.getBoundingClientRect();
      const { paddingLeft, paddingRight, overflowY } = getComputedStyle(el);
      return { left, right, top, bottom, paddingLeft, paddingRight, overflowY, clientHeight: el.clientHeight, scrollHeight: el.scrollHeight };
    };
    const form = element.closest('form');
    const panel = element.closest('.workspace-conversation');
    const body = panel.parentElement;
    const action = read(element);
    const clips = [];
    for (let parent = element.parentElement; parent; parent = parent.parentElement) {
      const css = getComputedStyle(parent);
      if (css.overflowY === 'visible' && css.overflowX === 'visible') continue;
      const rect = parent.getBoundingClientRect();
      clips.push({ name: parent.className, left: rect.left + parent.clientLeft, right: rect.left + parent.clientLeft + parent.clientWidth, top: rect.top + parent.clientTop, bottom: rect.top + parent.clientTop + parent.clientHeight });
    }
    const inside = [{ left: 0, right: innerWidth, top: 0, bottom: innerHeight }, ...clips].every(box =>
      action.left >= box.left - 1 && action.right <= box.right + 1 && action.top >= box.top - 1 && action.bottom <= box.bottom + 1);
    const hit = element.contains(document.elementFromPoint((action.left + action.right) / 2, (action.top + action.bottom) / 2));
    return { screen: [innerWidth, innerHeight], panel: read(panel), body: read(body), form: read(form), input: read(form.querySelector('textarea')), action, clips, inside, hit };
  });
}
async function readingArea(page) {
  return page.evaluate(() => {
    const panel = document.querySelector('.workspace-conversations');
    const log = document.querySelector('.workspace-conversation-messages');
    const input = document.querySelector('.workspace-conversation-compose');
    const main = document.querySelector('.main-content') || panel;
    const transcript = document.querySelector('.workspace-conversation-transcript');
    const card = document.querySelector('.workspace-conversation-composer-card');
    const measure = element => {
      const rect = element.getBoundingClientRect();
      const style = getComputedStyle(element);
      return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, width: rect.width, height: rect.height, paddingLeft: style.paddingLeft, paddingRight: style.paddingRight };
    };
    return { panel: measure(panel), log: measure(log), input: measure(input), main: measure(main), transcript: measure(transcript), card: measure(card), overflow: document.documentElement.scrollWidth > innerWidth };
  });
}
try {
  const page = await browser.newPage({ viewport: { width: 1200, height: 850 } });
  page.on('pageerror', error => errors.push(error.message));
  const url = `http://127.0.0.1:${server.httpServer.address().port}/__conversation`;
  for (const outcome of ['authentication_required', 'unknown']) {
    const harness = await browser.newPage({ viewport: { width: 1200, height: 850 } });
    harness.on('pageerror', error => errors.push(error.message));
    // The first fixture page also waits for Vite's cold dependency optimizer.
    await harness.goto(`${url}?fixture-stream=stopped&harness-idle=${outcome}`, { timeout: 120_000 });
    await selectExecutor(harness, 'acp.deepseek-harness');
    await harness.getByRole('button', { name: '新建对话', exact: true }).click();
    const draft = harness.getByRole('textbox', { name: '消息', exact: true });
    await draft.fill('验证原生 Harness 连接状态');
    await harness.getByRole('button', { name: '发送', exact: true }).click();
    const reconnect = harness.getByRole('button', { name: '重新连接', exact: true });
    if (outcome === 'unknown') {
      await harness.getByRole('status').filter({ hasText: '连接中断，回复暂不可用' }).waitFor();
      await reconnect.first().waitFor();
    } else {
      await harness.getByText('Harness 未通过认证，请在官方客户端检查登录后再试。', { exact: true }).waitFor();
      assert.equal(await reconnect.count(), 0, 'settled Harness has no persistent stream to reconnect');
    }
    await harness.close();
  }
  const modelPage = await browser.newPage({ viewport: { width: 1200, height: 850 } });
  modelPage.on('pageerror', error => errors.push(error.message));
  await modelPage.goto(url);
  await modelPage.getByText('还没有对话，发送消息即可新建。').waitFor();
  await selectExecutor(modelPage, 'personal.codex');
  await modelPage.getByRole('button', { name: '新建对话', exact: true }).click();
  const modelDraft = modelPage.getByRole('textbox', { name: '消息', exact: true });
  await modelDraft.fill('首条消息使用指定模型');
  const modelMenu = modelPage.locator('.conversation-composer-model-menu');
  await modelMenu.locator('summary').click();
  await modelPage.getByRole('button', { name: 'GPT-5.6 Terra', exact: true }).click();
  assert.equal(await modelPage.evaluate(() => Number(sessionStorage.getItem('fixture-create-count') || '0')), 0,
    'choosing a model must not create an empty conversation');
  await selectExecutor(modelPage, 'acp.deepseek-harness');
  await selectExecutor(modelPage, 'personal.codex');
  assert.equal(await modelDraft.inputValue(), '首条消息使用指定模型');
  assert.match(await modelMenu.locator('summary').innerText(), /terra/i,
    'changing executor and returning must preserve the workspace model selection');
  await modelMenu.locator('summary').click();
  await modelPage.getByRole('button', { name: 'GPT-5.6 Terra', exact: true }).waitFor();
  await modelPage.screenshot({ path: resolve(evidence, 'codex-model-menu.png') });
  await modelMenu.locator('summary').click();
  await modelPage.getByRole('button', { name: '发送', exact: true }).click();
  await modelPage.waitForFunction(() => sessionStorage.getItem('fixture-last-sent-model') === 'gpt-5.6-terra');
  assert.equal(await modelPage.evaluate(() => Number(sessionStorage.getItem('fixture-create-count'))), 1);
  await modelPage.reload();
  await modelPage.getByRole('log', { name: '对话消息' }).getByText('首条消息使用指定模型', { exact: true }).waitFor();
  assert.match(await modelMenu.locator('summary').innerText(), /terra/i,
    'the selected model must survive reload for the new conversation');
  await modelMenu.locator('summary').press('Enter');
  const selectedModel = modelPage.getByRole('button', { name: 'GPT-5.6 Terra', exact: true });
  await selectedModel.waitFor();
  assert.equal(await selectedModel.getAttribute('aria-pressed'), 'true');
  await modelMenu.locator('summary').press('Escape');
  assert.equal(await modelMenu.getAttribute('open'), null);
  await modelMenu.locator('summary').click();
  await modelPage.getByRole('button', { name: '执行器默认', exact: true }).click();
  await modelMenu.locator('summary').click();
  assert.equal(await modelPage.getByRole('button', { name: '执行器默认', exact: true }).getAttribute('aria-pressed'), 'true');
  await modelMenu.locator('summary').press('Escape');
  for (const width of [320, 1440]) {
    await modelPage.setViewportSize({ width, height: width === 320 ? 560 : 900 });
    if (width === 1440) await modelPage.getByRole('button', { name: '打开右侧栏', exact: true }).click();
    await modelMenu.locator('summary').click();
    const entry = modelPage.getByRole('button', { name: 'GPT-5.6 Terra', exact: true });
    await entry.click({ trial: true });
    const bounds = await modelPage.locator('.conversation-composer-model-options').boundingBox();
    assert.ok(bounds.x >= 0 && bounds.y >= 0 && bounds.x + bounds.width <= width + 1,
      `model menu fits the ${width}px viewport`);
    await modelPage.screenshot({ path: resolve(evidence, `codex-model-menu-${width}.png`) });
    await modelMenu.locator('summary').press('Escape');
  }
  composerModelCases.push('workspace-model-selection-creates-no-empty-session', 'first-message-delivers-selected-model',
    'executor-switch-preserves-model-selection', 'model-selection-restores-after-reload', 'model-default-and-menu-keyboard',
    'model-menu-fits-compact-and-split-view');
  await modelPage.close();
  const acpModelPage = await browser.newPage({ viewport: { width: 1200, height: 850 } });
  acpModelPage.on('pageerror', error => errors.push(error.message));
  await acpModelPage.goto(url);
  await acpModelPage.getByText('还没有对话，发送消息即可新建。').waitFor();
  await selectExecutor(acpModelPage, 'acp.deepseek-harness');
  await acpModelPage.getByRole('button', { name: '新建对话', exact: true }).click();
  const acpMenu = acpModelPage.locator('.conversation-composer-model-menu');
  await acpMenu.locator('summary').click();
  await acpModelPage.getByRole('button', { name: 'Harness Model', exact: true }).click();
  assert.equal(await acpModelPage.evaluate(() => Number(sessionStorage.getItem('fixture-create-count') || '0')), 0,
    'ACP model discovery must not create a managed session');
  await acpMenu.locator('summary').click();
  await acpModelPage.getByRole('button', { name: 'Harness Model', exact: true }).waitFor();
  assert.equal(await acpMenu.locator('summary').innerText(), 'Harness Model');
  await acpModelPage.getByRole('textbox', { name: '消息', exact: true }).fill('首轮使用 Harness 模型');
  await acpModelPage.getByRole('button', { name: '发送', exact: true }).click();
  await acpModelPage.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-model-lifecycle') || '[]').includes('send'));
  assert.deepEqual(await acpModelPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-model-lifecycle'))),
    ['create', 'model.set', 'send'], 'the chosen ACP model must be confirmed before the first prompt');
  assert.equal(await acpModelPage.evaluate(() => sessionStorage.getItem('fixture-opencode-requested-model')),
    JSON.stringify(['himind', 'fixture-model']));
  assert.equal(await acpModelPage.evaluate(() => sessionStorage.getItem('fixture-last-sent-model')),
    JSON.stringify(['himind', 'fixture-model']));
  composerModelCases.push('acp-model-discovery-does-not-create-a-session', 'acp-first-prompt-waits-for-model-confirmation');
  await acpModelPage.close();

  const openCodeDraft = await browser.newPage({ viewport: { width: 1200, height: 850 } });
  openCodeDraft.on('pageerror', error => errors.push(error.message));
  await openCodeDraft.goto(`${url}?opencode-models`);
  await selectExecutor(openCodeDraft, 'acp.opencode');
  const openCodeModel = openCodeDraft.locator('.conversation-composer-model-menu summary');
  await openCodeModel.click();
  await openCodeDraft.getByRole('button', { name: 'Model B · route-b', exact: true }).click();
  assert.equal(await openCodeDraft.evaluate(() => sessionStorage.getItem('fixture-create-count')), null);
  await openCodeDraft.getByRole('textbox', { name: '消息', exact: true }).fill('首轮使用 OpenCode 模型');
  await openCodeDraft.getByRole('button', { name: '发送', exact: true }).click();
  await openCodeDraft.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-model-lifecycle') || '[]').includes('send'));
  assert.deepEqual(await openCodeDraft.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-model-lifecycle'))), ['create', 'model.set', 'send']);
  assert.equal(await openCodeDraft.evaluate(() => sessionStorage.getItem('fixture-opencode-requested-model')), 'himind/route-b/model-b');
  assert.equal(await openCodeDraft.evaluate(() => sessionStorage.getItem('fixture-last-sent-model')), 'himind/route-b/model-b');
  composerModelCases.push('opencode-first-prompt-uses-selected-native-model');
  await openCodeDraft.close();

  const acpModelFailure = await browser.newPage({ viewport: { width: 1200, height: 850 } });
  acpModelFailure.on('pageerror', error => errors.push(error.message));
  await acpModelFailure.goto(`${url}?harness-model-error`);
  await acpModelFailure.getByText('还没有对话，发送消息即可新建。').waitFor();
  await selectExecutor(acpModelFailure, 'acp.deepseek-harness');
  await acpModelFailure.getByRole('button', { name: '新建对话', exact: true }).click();
  const failingMenu = acpModelFailure.locator('.conversation-composer-model-menu');
  await failingMenu.locator('summary').click();
  await acpModelFailure.getByRole('button', { name: 'Harness Model', exact: true }).click();
  const failingDraft = acpModelFailure.getByRole('textbox', { name: '消息', exact: true });
  await failingDraft.fill('模型切换失败后保留草稿');
  await acpModelFailure.getByRole('button', { name: '发送', exact: true }).click();
  await acpModelFailure.getByText('未能确认所选模型，原消息已保留。', { exact: true }).waitFor();
  assert.equal(await failingDraft.inputValue(), '模型切换失败后保留草稿');
  assert.deepEqual(await acpModelFailure.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-model-lifecycle'))), ['create', 'model.set']);
  await acpModelFailure.reload();
  await acpModelFailure.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]')?.value === '模型切换失败后保留草稿');
  assert.deepEqual(await acpModelFailure.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-model-lifecycle'))), ['create', 'model.set']);
  composerModelCases.push('acp-model-change-failure-preserves-first-message');
  await acpModelFailure.close();
  await page.goto(url);
  await page.getByText('还没有对话，发送消息即可新建。').waitFor();
  await selectExecutor(page, 'personal.codex');
  await page.getByRole('button', { name: '新建对话' }).click();
  const input = page.getByRole('textbox', { name: '消息', exact: true });
  await input.fill('第一轮：只返回建议');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.getByRole('button', { name: '停止本轮', exact: true }).waitFor();
  await input.fill('运行中草稿');
  await input.press('Enter');
  assert.equal(await input.inputValue(), '运行中草稿\n');
  assert.equal(await page.getByRole('button', { name: '发送', exact: true }).count(), 0);
  assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).events.filter(row => row.event.event_type === 'message.user').length), 1);
  await page.getByRole('button', { name: '停止本轮' }).click();
  await page.getByText('本轮已停止', { exact: true }).waitFor();
  const conversationList = page.locator('.conversation-session-link');
  await input.fill('保留在第一个会话的草稿');
  await prepareConversation(page);
  await permissionTrigger(page).waitFor();
  await input.fill('保留在第二个会话的草稿');
  await conversationList.nth(1).click();
  assert.equal(await input.inputValue(), '保留在第一个会话的草稿');
  await conversationList.nth(0).click();
  assert.equal(await input.inputValue(), '保留在第二个会话的草稿');
  await page.evaluate(() => {
    const key = 'managed-conversation-browser-backend';
    const backend = JSON.parse(localStorage.getItem(key));
    const session = backend.sessions[0];
    for (let index = 0; index < 40; index += 1) {
      const sequence = backend.events.filter(event => event.session_id === session.session_id).length + 1;
      backend.events.push({ session_id: session.session_id, sequence, observed_at: '1794981081', event: { provider_event_id: `long-${sequence}`, event_type: 'message.assistant', turn_id: `long-${sequence}`, payload: { content: `长会话消息 ${index}` } } });
    }
    localStorage.setItem(key, JSON.stringify(backend));
  });
  await page.reload();
  await page.getByText('长会话消息 39', { exact: true }).waitFor();
  const log = page.getByRole('log', { name: '对话消息' });
  await log.evaluate(element => { element.scrollTop = 1300; element.dispatchEvent(new Event('scroll')); });
  await page.waitForFunction(() => {
    const state = JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project'));
    return state?.reading[state.selectedSessionId]?.top >= 1200 && !state.reading[state.selectedSessionId].follow;
  });
  const saved = await page.evaluate(() => JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project')));
  const selectedBeforeReload = saved.selectedSessionId;
  const persistedDraft = (page, id) => page.evaluate(id => {
    const individual = localStorage.getItem('workspace-conversation-draft.v2:fixture-project:drafts:' + encodeURIComponent(id));
    return individual ?? JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project'))?.drafts?.[id];
  }, id);
  assert.equal(await persistedDraft(page, selectedBeforeReload), '保留在第二个会话的草稿');
  assert.ok(saved.reading[selectedBeforeReload].top >= 1200);
  assert.equal(saved.reading[selectedBeforeReload].follow, false);
  await page.reload();
  await page.getByText('长会话消息 39', { exact: true }).waitFor();
  assert.equal(await input.inputValue(), '保留在第二个会话的草稿');
  const restoredTop = await log.evaluate(element => element.scrollTop);
  assert.ok(Math.abs(restoredTop - saved.reading[selectedBeforeReload].top) <= 2);
  await input.fill('第二轮');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.getByRole('button', { name: '停止本轮' }).click();
  await page.getByText('本轮已停止', { exact: true }).waitFor();
  await page.goto(`${url}?uncertain=1`);
  await input.fill('投递待核对');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.getByText('有一项投递待核对').waitFor();
  await page.waitForFunction(() => document.querySelector('.conversation-session-link[aria-pressed="false"]:not(:disabled)'));
  const pendingKey = 'workspace-conversation-pending.v1:fixture-project';
  const firstPending = await page.evaluate(key => JSON.parse(localStorage.getItem(key)), pendingKey);
  assert.equal(firstPending.additional, undefined, 'one request still uses the legacy persisted shape');
  assert.equal(await input.isEnabled(), true);
  assert.equal(await page.getByRole('button', {name:'发送', exact:true}).isDisabled(), true);
  await input.fill('等待核对时写下的后续草稿');
  await conversationList.and(page.locator('[aria-pressed="false"]')).click();
  await page.getByText('有一项投递待核对').waitFor({ state: 'detached' });
  assert.equal(await input.isEnabled(), true);
  assert.equal(await page.getByRole('button', { name: '新建对话' }).isEnabled(), true);
  await input.fill('另一个会话的独立投递');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.getByText('有一项投递待核对').waitFor();
  await page.reload();
  await page.getByRole('button', { name: '核对投递' }).click();
  await page.getByRole('button', { name: '停止本轮' }).click();
  await page.getByText('本轮已停止', { exact: true }).waitFor();
  assert.deepEqual(await page.evaluate(key => JSON.parse(localStorage.getItem(key)), pendingKey), firstPending,
    'reconciling one conversation preserves the other request and its content');
  await conversationList.and(page.locator('[aria-pressed="false"]')).click();
  await page.getByText('有一项投递待核对').waitFor();
  assert.equal(await input.inputValue(), '等待核对时写下的后续草稿');
  assert.equal(await input.isEnabled(), true);
  await page.getByRole('button', { name: '核对投递' }).click();
  await page.getByRole('button', { name: '停止本轮' }).click();
  await page.getByText('本轮已停止', { exact: true }).waitFor();
  assert.equal(await input.inputValue(), '等待核对时写下的后续草稿');
  const state = await page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.equal(state.events.filter(event => event.event.event_type === 'message.user').length, 4);
  assert.equal(state.interrupted.length, 4);
  await page.goto(`${url}?rejected=1`);
  await input.fill('会话冷恢复被拒绝时保留草稿');
  const send = page.getByRole('button', { name: '发送', exact: true });
  await send.click();
  await page.getByText('Codex 无法继续此会话，消息未发送。请在原客户端检查会话及模型服务。', { exact: true }).waitFor();
  await page.getByText('有一项投递待核对').waitFor({ state: 'detached' });
  assert.equal(await input.inputValue(), '会话冷恢复被拒绝时保留草稿');
  assert.equal(await send.isEnabled(), true);
  assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).events.length), state.events.length);
  await page.evaluate(key => localStorage.setItem(key, JSON.stringify({
    request_id: 'fixture-unverified-create',
    operation: 'create',
    workspace_root: 'C:/fixture/workspace',
  })), pendingKey);
  await page.reload();
  await page.getByText(/连接中断，新对话尚未打开|连接中断，首条消息可能已发送/).waitFor();
  assert.equal(await executorTrigger(page).getAttribute('aria-disabled'), 'true');
  assert.equal(await input.isEnabled(), true);
  await page.getByRole('button', {name:'结束等待', exact:true}).waitFor();
  await page.getByRole('button', { name: '刷新状态' }).click();
  await page.getByText('暂未查到原会话，草稿已保留。', {exact:true}).waitFor();
  await page.getByRole('button', {name:'结束等待', exact:true}).waitFor();
  assert.equal(await page.evaluate(key => JSON.parse(localStorage.getItem(key)).request_id, pendingKey), 'fixture-unverified-create');
  await page.evaluate(key => localStorage.removeItem(key), pendingKey);
  await page.reload();
  await page.screenshot({ path: resolve(evidence, 'desktop-fixture.png') });
  const geometry = await page.locator('.workspace-conversation-transcript,.workspace-conversation-composer-card').evaluateAll(elements => elements.map(element => {
    const { left, right } = element.getBoundingClientRect();
    return { element: element.className, left, right };
  }));
  assert.equal(geometry.length, 2);
  assert.ok(geometry.every(item => Math.abs(item.left - geometry[0].left) <= 1 && Math.abs(item.right - geometry[0].right) <= 1), 'transcript and composer edges stay aligned');
  const richContext = await browser.newContext({ permissions: ['clipboard-read', 'clipboard-write'], viewport: { width: 1200, height: 850 } });
  const richPage = await richContext.newPage();
  richPage.on('pageerror', error => errors.push(error.message));
  const remoteRequests = [];
  await richPage.route('https://example.invalid/**', async route => {
    remoteRequests.push(route.request().url());
    await route.abort();
  });
  await richPage.goto(`${url}?markdown=1`);
  await richPage.getByRole('button', { name: '新建对话' }).click();
  await richPage.getByRole('textbox', { name: '消息', exact: true }).fill('**保持用户原文**');
  await richPage.getByRole('button', { name: '发送', exact: true }).click();
  const activity = richPage.locator('.managed-tool-activity').filter({ hasText: '查询项目' });
  await activity.getByText('进行中', { exact: true }).waitFor();
  await richPage.getByRole('heading', { name: '预览标题' }).waitFor();
  await richPage.screenshot({ path: resolve(evidence, 'streaming-preview-fixture.png') });
  await richPage.evaluate(() => window.dispatchEvent(new Event('fixture-complete-turn')));
  await activity.getByText('失败', { exact: true }).waitFor();
  await richPage.getByRole('heading', { name: '回答标题' }).waitFor();
  await richPage.getByRole('heading', { name: '预览标题' }).waitFor({ state: 'detached' });
  assert.equal(await richPage.locator('.managed-tool-activity').count(), 1);
  await richPage.evaluate(() => window.dispatchEvent(new Event('fixture-end-turn')));
  await richPage.getByRole('cell', { name: 'two', exact: true }).waitFor();
  await richPage.locator('.assistant strong').getByText('强调文本', { exact: true }).waitFor();
  await richPage.locator('.user').getByText('**保持用户原文**', { exact: true }).waitFor();
  await richPage.getByRole('button', { name: '复制回复', exact: true }).press('Enter');
  await richPage.getByText('回复已复制', { exact: true }).waitFor();
  assert.ok((await richPage.evaluate(() => navigator.clipboard.readText())).includes('## 回答标题'));
  await richPage.getByRole('button', { name: '复制代码' }).click();
  await richPage.getByText('已复制', { exact: true }).waitFor();
  assert.equal(await richPage.evaluate(() => navigator.clipboard.readText()), 'const greeting = "你好";');
  await richPage.getByRole('link', { name: '正常链接' }).press('Enter');
  assert.equal(await richPage.evaluate(() => sessionStorage.getItem('fixture-opened-external-url')), 'https://example.invalid/docs');
  assert.equal(await richPage.getByRole('link', { name: /本地文件|脚本链接/ }).count(), 0);
  assert.equal(await richPage.locator('.assistant :is(img, iframe)').count(), 0);
  assert.deepEqual(remoteRequests, []);
  await richPage.screenshot({ path: resolve(evidence, 'rich-timeline-fixture.png') });
  await richPage.getByRole('textbox', { name: '消息', exact: true }).fill('两个入口共用这份草稿');
  const richSession = await richPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).sessions[0].session_id);
  await richPage.goto(`${url}?ai-entry=1&registry-error=1`);
  await richPage.getByRole('alert').filter({ hasText: '无法读取项目，请重试。' }).waitFor();
  await richPage.getByRole('button', { name: '重试', exact: true }).click();
  const projectPicker = richPage.getByRole('combobox', { name: '项目', exact: true });
  const projectContext = richPage.getByRole('button', { name: '项目与目录', exact: true });
  await projectPicker.or(projectContext).first().waitFor();
  if (!await projectPicker.isVisible()) await projectContext.click();
  await projectPicker.selectOption({ label: '项目会话夹具' });
  if (await projectContext.getAttribute('aria-expanded') === 'true') await richPage.keyboard.press('Escape');
  await richPage.locator(`[data-session-row="${richSession}"]`).first().click();
  await richPage.getByRole('heading', { name: '回答标题' }).waitFor();
  assert.equal(await richPage.getByRole('textbox', { name: '消息', exact: true }).inputValue(), '两个入口共用这份草稿');
  await richPage.screenshot({ path: resolve(evidence, 'ai-entry-fixture.png') });
  await richContext.close();
  const organizationContext = await browser.newContext({ viewport: { width: 1200, height: 850 } });
  const organize = await organizationContext.newPage();
  organize.on('pageerror', error => errors.push(error.message));
  await organize.goto(url);
  await selectExecutor(organize, 'personal.codex');
  await prepareConversation(organize);
  await permissionTrigger(organize).waitFor();
  const organizeDraft = organize.getByRole('textbox', { name: '消息', exact: true });
  await organizeDraft.fill('归档恢复保留中文草稿');
  async function renameConversation(title) {
    await (await sessionAction(organize, '重命名')).click();
    const titleInput = organize.getByRole('textbox', { name: '会话标题', exact: true });
    await titleInput.fill(title);
    assert.equal(await organize.getByRole('dialog', { name: '重命名对话', exact: true }).count(), 0);
    await titleInput.press('Enter');
    await titleInput.waitFor({ state: 'detached' });
    await organize.getByRole('heading', { name: title, exact: true }).waitFor();
  }
  await renameConversation('ÉTÉ 中文复核');
  await prepareConversation(organize);
  await permissionTrigger(organize).waitFor();
  await renameConversation('普通对话');
  const organizationList = organize.locator('.conversation-session-link');
  await organizationList.filter({ hasText: 'ÉTÉ 中文复核' }).click();
  assert.equal(await organizeDraft.inputValue(), '归档恢复保留中文草稿');
  await (await sessionAction(organize, '置顶')).click();
  await (await sessionAction(organize, '取消置顶')).waitFor();
  assert.ok((await organizationList.first().innerText()).includes('ÉTÉ 中文复核'));
  await organize.getByRole('searchbox', { name: '搜索对话' }).fill('été 中文');
  await organize.waitForFunction(() => document.querySelectorAll('.conversation-session-link').length === 1);
  assert.ok((await organizationList.first().innerText()).includes('ÉTÉ 中文复核'));
  await organize.getByRole('searchbox', { name: '搜索对话' }).fill('不存在的标题');
  await organize.getByText('没有匹配的对话。', { exact: true }).waitFor();
  assert.equal(await organize.getByRole('textbox', { name: '消息', exact: true }).isVisible(), true, 'history search must keep the open conversation visible');
  await organize.getByRole('searchbox', { name: '搜索对话' }).fill('');
  await organizationList.filter({ hasText: 'ÉTÉ 中文复核' }).click();
  await (await sessionAction(organize, '归档')).click();
  await organizationList.filter({ hasText: 'ÉTÉ 中文复核' }).waitFor({ state: 'detached' });
  await organize.getByRole('combobox', { name: '对话状态' }).selectOption('archived');
  await organizationList.filter({ hasText: 'ÉTÉ 中文复核' }).click();
  await (await sessionAction(organize, '恢复会话')).waitFor();
  assert.equal(await organizeDraft.inputValue(), '归档恢复保留中文草稿');
  await organize.screenshot({ path: resolve(evidence, 'archived-conversation-fixture.png') });
  await (await sessionAction(organize, '恢复会话')).click();
  await organize.getByText('还没有归档的对话。', { exact: true }).waitFor();
  await organize.getByRole('combobox', { name: '对话状态' }).selectOption('active');
  await (await sessionAction(organize, '取消置顶')).waitFor();
  await organize.reload();
  await (await sessionAction(organize, '取消置顶')).waitFor();
  assert.equal(await organizeDraft.inputValue(), '归档恢复保留中文草稿');
  await organize.goto(`${url}?organization-error=1`);
  await (await sessionAction(organize, '取消置顶')).click();
  await organize.getByRole('alert').filter({ hasText: '操作未完成' }).waitFor();
  assert.ok(await (await sessionAction(organize, '取消置顶')).isVisible());
  await (await sessionAction(organize, '取消置顶')).click();
  await (await sessionAction(organize, '置顶')).waitFor();
  await renameConversation('');
  const organizedBackend = await organize.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.equal(organizedBackend.sessions.length, 2);
  assert.equal(organizedBackend.events.length, 0, 'organization must not invent native messages');
  await organize.screenshot({ path: resolve(evidence, 'conversation-organization-fixture.png') });
  await organizationContext.close();
  const historyContext = await browser.newContext({ viewport: { width: 1200, height: 850 } });
  const historyPage = await historyContext.newPage();
  historyPage.on('pageerror', error => errors.push(error.message));
  await historyPage.goto(url);
  await historyPage.evaluate(() => {
    const session_id = `managed:${crypto.randomUUID()}`;
    const session = { session_id, runtime_provider: 'personal.codex', provider_session_id: 'long-native', workspace_ref: 'C:/fixture/项目目录', project_id: 'fixture-project' };
    const events = Array.from({ length: 1201 }, (_, index) => ({ session_id, sequence: index + 1, observed_at: '1794981081', event: { provider_event_id: `long-${index}`, event_type: index === 0 ? 'turn.started' : 'message.assistant', turn_id: 'long-active', payload: { content: `千条历史 ${index}` } } }));
    localStorage.setItem('managed-conversation-browser-backend', JSON.stringify({ sessions: [session], events, receipts: {}, interrupted: [] }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: session_id, drafts: {}, reading: {}, defaultProvider: 'personal.codex' }));
  });
  await historyPage.reload();
  await historyPage.getByText('千条历史 1200', { exact: true }).waitFor();
  assert.equal(await historyPage.locator('[data-sequence]').count(), 100);
  assert.equal(await historyPage.getByText('千条历史 1', { exact: true }).count(), 0);
  await historyPage.getByRole('button', { name: '停止本轮', exact: true }).waitFor();
  assert.equal(await historyPage.evaluate(() => JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project')).defaultProvider), 'personal.codex');
  const historyLog = historyPage.getByRole('log', { name: '对话消息' });
  await historyLog.evaluate(element => { element.scrollTop = 0; element.dispatchEvent(new Event('scroll')); });
  const anchorBefore = await historyPage.locator('[data-sequence="1102"]').evaluate(element => element.getBoundingClientRect().top);
  await historyPage.getByRole('button', { name: '加载更早的消息', exact: true }).click();
  await historyPage.getByText('千条历史 1001', { exact: true }).waitFor();
  const anchorAfter = await historyPage.locator('[data-sequence="1102"]').evaluate(element => element.getBoundingClientRect().top);
  assert.ok(Math.abs(anchorBefore - anchorAfter) <= 2, `backfill moved visible anchor: ${anchorBefore} -> ${anchorAfter}`);
  assert.equal(await historyPage.locator('[data-sequence]').count(), 200);
  await historyPage.getByRole('button', { name: '加载更早的消息', exact: true }).click();
  await historyPage.getByText('千条历史 901', { exact: true }).waitFor();
  assert.equal(await historyPage.locator('[data-sequence]').count(), 200);
  await historyPage.getByRole('button', { name: '停止本轮', exact: true }).waitFor();
  await historyPage.getByRole('textbox', { name: '消息', exact: true }).fill('长历史独立草稿');
  const historicTop = await historyLog.evaluate(element => {
    element.scrollTop += 200;
    element.dispatchEvent(new Event('scroll'));
    return element.scrollTop;
  });
  await historyPage.waitForFunction(top => {
    const state = JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project'));
    const reading = state.reading[state.selectedSessionId];
    return reading?.follow === false && reading.anchor < 1102 && Math.abs(reading.top - top) <= 1;
  }, historicTop);
  const historicAnchor = await historyPage.evaluate(() => {
    const state = JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project'));
    return state.reading[state.selectedSessionId];
  });
  await historyPage.evaluate(() => sessionStorage.removeItem('fixture-history-reads'));
  await historyPage.reload();
  await historyPage.locator(`[data-sequence="${historicAnchor.anchor}"]`).waitFor();
  assert.equal(await historyPage.getByRole('textbox', { name: '消息', exact: true }).inputValue(), '长历史独立草稿');
  const restoredAnchorOffset = await historyPage.locator(`[data-sequence="${historicAnchor.anchor}"]`).evaluate(element => element.getBoundingClientRect().top - element.closest('[role="log"]').getBoundingClientRect().top);
  assert.ok(Math.abs(restoredAnchorOffset - historicAnchor.offset) <= 2, 'distant anchor was not restored');
  await historyPage.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-history-reads') || '[]')
    .some(read => read.direction === 'latest'));
  const reads = await historyPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-history-reads')));
  assert.equal(reads[0].direction, 'after');
  assert.ok(reads[0].cursor?.endsWith(':' + (historicAnchor.anchor - 24)), 'distant restore seeks around the saved anchor before reading the tail');
  assert.equal(reads[1].direction, 'latest');
  assert.equal(reads.filter(read => read.direction === 'latest').length, 1);
  assert.ok(reads.slice(2).every(read => Number(read.cursor?.split(':').at(-1)) >= 1102),
    'after the anchor seek only the live cursor should advance');
  assert.ok(reads.every(read => read.count <= 100));
  await historyPage.evaluate(() => window.dispatchEvent(new Event('fixture-append-history')));
  await historyPage.getByRole('button', { name: '返回最新消息', exact: true }).click();
  await historyPage.getByText('读取旧页期间到达的新消息', { exact: true }).waitFor();
  assert.ok(await historyPage.locator('[data-sequence]').count() <= 200);
  await historyPage.evaluate(() => {
    const state = JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project'));
    sessionStorage.setItem('fixture-pending-input', JSON.stringify({ [state.selectedSessionId]: ['approval', 'question'] }));
  });
  const pendingInput = historyPage.getByRole('status').filter({ hasText: '此会话等待你处理审批、回答' });
  await pendingInput.waitFor();
  assert.equal(await historyPage.getByText('正在运行', { exact: true }).count(), 0);
  await historyPage.getByRole('button', { name: '加载更早的消息', exact: true }).click();
  await historyPage.getByRole('button', { name: '返回最新消息', exact: true }).waitFor();
  await pendingInput.waitFor();
  await historyPage.reload();
  await pendingInput.waitFor();
  await historyPage.getByRole('button', { name: '新建对话', exact: true }).click();
  await pendingInput.waitFor({ state: 'detached' });
  await historyPage.locator('.conversation-session-link').first().click();
  await pendingInput.waitFor();
  await historyPage.evaluate(() => sessionStorage.removeItem('fixture-pending-input'));
  await pendingInput.waitFor({ state: 'detached' });
  await historyPage.getByRole('button', { name: '停止本轮', exact: true }).click();
  await historyPage.getByText('本轮已停止', { exact: true }).waitFor();
  await historyPage.screenshot({ path: resolve(evidence, 'bounded-history-fixture.png') });
  await historyContext.close();
  for (const scenario of [
    ...[320, 360, 420, 768, 1024, 1440].flatMap(width => ['light', 'dark'].map(theme => ({ width, theme, state: 'bound', query: '' }))),
    { width: 360, theme: 'light', state: 'unbound', query: '' },
    { width: 360, theme: 'dark', state: 'unavailable', query: '' },
    { width: 360, theme: 'light', state: 'bound', query: '&settings-error=1&executor-acp=1' },
  ]) {
    const context = await browser.newContext({ viewport: { width: scenario.width, height: 800 }, colorScheme: scenario.theme });
    const recordPage = await context.newPage();
    recordPage.on('pageerror', error => errors.push(error.message));
    try {
      await recordPage.goto(`${url}?executor-record=${scenario.state}${scenario.query}`);
      await prepareConversation(recordPage);
      await permissionTrigger(recordPage).waitFor();
      const draft = recordPage.getByRole('textbox', { name: '消息', exact: true });
      await draft.fill('查看实例保留草稿');
      await showSessionDetails(recordPage);
      const record = recordPage.locator('details[aria-label="执行器实例记录"]');
      const label = scenario.state === 'bound' ? '已绑定' : scenario.state === 'unbound' ? '未记录' : '待核对';
      await record.locator('summary').filter({ hasText: `执行器实例 · ${label}` }).waitFor();
      await record.locator('summary').click();
      if (scenario.state === 'bound') {
        await record.getByText('fixture-native-1', { exact: true }).waitFor();
        await record.getByText('user-entered-v0', { exact: true }).waitFor();
        await record.getByText('actual-v1', { exact: true }).waitFor();
        assert.equal(await record.getByText(scenario.query ? '协议报告版本' : '实测 CLI 版本', { exact: true }).count(), 1);
        assert.equal(await record.locator('time').getAttribute('datetime'), '2026-11-25T12:00:00Z');
        await record.getByText('创建时记录，未核验当前可用性或认证。摘要仅含启动文件。', { exact: true }).waitFor();
      } else {
        await record.getByText(scenario.state === 'unbound'
          ? '此会话未记录具体实例，历史记录保留；不会根据当前配置补绑。'
          : '未能读取实例记录，请刷新设置后核对。', { exact: true }).waitFor();
        assert.equal(await record.locator('dl').count(), 0);
      }
      const bounds = await record.evaluate(element => {
        const panel = element.closest('.workspace-conversation-settings');
        const rect = panel.getBoundingClientRect();
        return { pageOverflow: document.documentElement.scrollWidth > innerWidth + 1,
          panelOverflow: panel.scrollWidth > panel.clientWidth + 1,
          valuesOverflow: [...element.querySelectorAll('dd')].some(value => value.scrollWidth > value.clientWidth + 1),
          left: rect.left, right: rect.right, width: innerWidth };
      });
      assert(!bounds.pageOverflow && !bounds.panelOverflow && !bounds.valuesOverflow);
      assert(bounds.left >= -1 && bounds.right <= bounds.width + 1);
      assert.equal(await draft.inputValue(), '查看实例保留草稿');
      const backend = await recordPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
      assert.equal(backend.events.length, 0, 'reading persisted executor facts never sends a turn');
      if (scenario.width === 320 || scenario.state !== 'bound' || scenario.query) {
        await recordPage.screenshot({ path: resolve(evidence, `executor-record-${scenario.state}-${scenario.width}-${scenario.theme}${scenario.query ? '-settings-error' : ''}.png`) });
      }
      if (scenario.state === 'bound' && scenario.width === 360 && scenario.theme === 'light' && !scenario.query) {
        await record.getByText('程序路径', { exact: true }).scrollIntoViewIfNeeded();
        await recordPage.screenshot({ path: resolve(evidence, 'executor-record-bound-360-light-path.png') });
        await record.getByText('配置摘要', { exact: true }).scrollIntoViewIfNeeded();
        await recordPage.screenshot({ path: resolve(evidence, 'executor-record-bound-360-light-hashes.png') });
      }
      await recordPage.keyboard.press('Escape');
      await waitForSessionFocus(recordPage);
      executorRecordCases.push({ ...scenario, kind: 'browser-fixture-only', ...bounds, model_requests: 0, draft_preserved: true });
    } finally { await context.close(); }
  }
  writeFileSync(resolve(evidence, 'executor-record-cases.json'), JSON.stringify(executorRecordCases, null, 2));

  const settingsContext = await browser.newContext({ viewport: { width: 1200, height: 850 } });
  const settingsPage = await settingsContext.newPage();
  settingsPage.on('pageerror', error => errors.push(error.message));
  settingsPage.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await settingsPage.goto(url);
  await selectExecutor(settingsPage, 'personal.codex');
  await prepareConversation(settingsPage);
  await permissionTrigger(settingsPage).waitFor();
  await settingsPage.getByRole('textbox', { name: '消息', exact: true }).fill('设置读取保留草稿');
  const settingsDraftBefore = await settingsPage.getByRole('textbox', { name: '消息', exact: true }).boundingBox();
  assert.equal(await settingsPage.evaluate(() => sessionStorage.getItem('fixture-settings-reads')), null);
  await showSessionDetails(settingsPage);
  const settingsPanel = settingsPage.getByRole('region', { name: '会话详情', exact: true });
  await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).waitFor();
  await settingsPanel.getByText('default-route · new-default-model · high', { exact: true }).waitFor();
  assert.equal(await settingsPanel.getByText('最近实际使用', { exact: true }).count(), 0);
  await settingsPanel.getByText('详细能力', { exact: true }).click();
  await settingsPanel.getByText('模型配置由 Codex 报告，不代表每轮实际调用。', { exact: true }).waitFor();
  await settingsPanel.getByText('详细能力', { exact: true }).click();
  const settingsGeometry = await settingsPage.evaluate(() => {
    const panel = document.querySelector('.workspace-conversation-settings').getBoundingClientRect();
    const draft = document.querySelector('.workspace-conversation-compose textarea').getBoundingClientRect();
    return { panelLeft: panel.left, panelRight: panel.right, panelBottom: panel.bottom, width: innerWidth, height: innerHeight,
      draft: { x: draft.x, y: draft.y, width: draft.width, height: draft.height }, overflow: document.documentElement.scrollWidth > innerWidth };
  });
  assert.deepEqual(settingsGeometry.draft, settingsDraftBefore, 'floating settings preserve the composer geometry');
  assert.ok(settingsGeometry.panelLeft >= 0 && settingsGeometry.panelRight <= settingsGeometry.width && settingsGeometry.panelBottom <= settingsGeometry.height);
  assert.equal(settingsGeometry.overflow, false);
  await settingsPage.screenshot({ path: resolve(evidence, 'native-model-settings-fixture.png') });
  // Executor selection is a new-conversation setting. Verify Harness in a
  // fresh context instead of trying to change the selected Codex session.
  const harnessSettingsContext = await browser.newContext({ viewport: { width: 1200, height: 850 } });
  const harnessSettingsPage = await harnessSettingsContext.newPage();
  harnessSettingsPage.on('pageerror', error => errors.push(error.message));
  harnessSettingsPage.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await harnessSettingsPage.goto(url);
  await selectExecutor(harnessSettingsPage, 'acp.deepseek-harness');
  await permissionTrigger(harnessSettingsPage).click();
  assert.equal(await permissionMenu(harnessSettingsPage).locator('[data-permission="workspace_tools"]').count(), 0);
  await harnessSettingsPage.keyboard.press('Escape');
  await prepareConversation(harnessSettingsPage);
  await showSessionDetails(harnessSettingsPage);
  const harnessSettingsPanel = harnessSettingsPage.getByRole('region', { name: '会话详情', exact: true });
  await harnessSettingsPanel.getByText('existing-route · existing-dsh-model · low', { exact: true }).waitFor();
  await harnessSettingsPanel.getByText('existing-route · previous-dsh-model', { exact: true }).waitFor();
  assert.equal(await harnessSettingsPanel.getByText('最近实际使用', { exact: true }).count(), 1);
  await harnessSettingsContext.close();

  const codexBusyContext = await browser.newContext({ viewport: { width: 360, height: 768 } });
  try {
    const page = await codexBusyContext.newPage();
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${url}?codex-write-busy=1`);
    await selectExecutor(page, 'personal.codex');
    await selectPermission(page, 'full_access');
    const draft = page.getByRole('textbox', { name: '消息', exact: true });
    const send = page.getByRole('button', { name: '发送', exact: true });
    await draft.fill('Codex 工作区占用时保留的草稿');
    await send.click();
    await page.getByText('有其他任务正在修改此工作区，消息未发送。请稍后再试。', { exact: true }).waitFor();
    await page.getByText('有一项投递待核对').waitFor({ state: 'detached' });
    assert.equal(await draft.inputValue(), 'Codex 工作区占用时保留的草稿');
    assert.equal(await send.isEnabled(), true);
    await page.screenshot({ path: resolve(evidence, 'codex-write-busy-360.png') });
    await page.reload();
    await draft.waitFor();
    assert.equal(await draft.inputValue(), 'Codex 工作区占用时保留的草稿');
    assert.deepEqual(await page.evaluate(() => ({
      events: JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).events.length,
      attempts: JSON.parse(sessionStorage.getItem('fixture-send-attempts')).length,
    })), { events: 0, attempts: 1 }, 'Codex busy rejection and reload never duplicate a send');
  } finally { await codexBusyContext.close(); }

  const harnessBusyContext = await browser.newContext({ viewport: { width: 360, height: 768 } });
  const harnessBusyPage = await harnessBusyContext.newPage();
  harnessBusyPage.on('pageerror', error => errors.push(error.message));
  try {
    await harnessBusyPage.goto(`${url}?harness-write-busy=1`);
    await selectExecutor(harnessBusyPage, 'acp.deepseek-harness');
    await selectPermission(harnessBusyPage, 'full_access');
    const draft = harnessBusyPage.getByRole('textbox', { name: '消息', exact: true });
    const send = harnessBusyPage.getByRole('button', { name: '发送', exact: true });
    await draft.fill('工作区占用时保留的草稿');
    await send.click();
    await harnessBusyPage.getByText('有其他任务正在修改此工作区，消息未发送。请稍后再试。', { exact: true }).waitFor();
    await harnessBusyPage.getByText('有一项投递待核对').waitFor({ state: 'detached' });
    assert.equal(await draft.inputValue(), '工作区占用时保留的草稿');
    assert.equal(await send.isEnabled(), true);
    await harnessBusyPage.screenshot({ path: resolve(evidence, 'harness-write-busy-360.png') });
    await harnessBusyPage.reload();
    await draft.waitFor();
    assert.equal(await draft.inputValue(), '工作区占用时保留的草稿');
    const busyState = await harnessBusyPage.evaluate(() => ({
      events: JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).events.length,
      attempts: JSON.parse(sessionStorage.getItem('fixture-send-attempts')).length,
    }));
    assert.deepEqual(busyState, { events: 0, attempts: 1 }, 'busy rejection and reload never duplicate a send');
    await harnessBusyPage.evaluate(() => {
      const key = 'managed-conversation-browser-backend';
      const backend = JSON.parse(localStorage.getItem(key));
      backend.executionAccess[backend.sessions[0].session_id] = 'unrecognized_access';
      localStorage.setItem(key, JSON.stringify(backend));
    });
    await harnessBusyPage.reload();
    await showSessionDetails(harnessBusyPage);
    const pane = harnessBusyPage.getByRole('region', { name: '会话详情', exact: true });
    await pane.getByText('权限待确认', { exact: true }).waitFor();
    await pane.getByText('尚未确认工具权限。', { exact: true }).waitFor();
    assert.equal(await pane.getByText('使用 Harness 原生只读策略；不可修改文件或执行命令。', { exact: true }).count(), 0);
  } finally { await harnessBusyContext.close(); }

  const harnessAuthGeometry = [];
  for (const mode of ['read_only', 'workspace_write', 'full_access']) {
    const context = await browser.newContext({ viewport: { width: 1024, height: 768 } });
    const authPage = await context.newPage();
    authPage.on('pageerror', error => errors.push(error.message));
    authPage.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
    try {
      await authPage.goto(`${url}?harness-auth-error=1`);
      await selectExecutor(authPage, 'acp.deepseek-harness');
      await selectPermission(authPage, mode);
      await authPage.getByRole('button', { name: '新建对话', exact: true }).click();
      const input = authPage.getByRole('textbox', { name: '消息', exact: true });
      await input.fill('认证失败保留原生会话');
      await authPage.getByRole('button', { name: '发送', exact: true }).click();
      const errorPanel = authPage.getByRole('region', { name: '本轮失败', exact: true });
      const guidance = authPage.getByText('Harness 未通过认证，请在官方客户端检查登录后再试。', { exact: true });
      await guidance.waitFor();
      assert.equal(await errorPanel.getByText('可发送新消息继续。', { exact: true }).count(), 0);
      const original = await authPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
      const originalSession = original.sessions[0];
      assert.equal(original.executionAccess[originalSession.session_id], mode);
      const originalEvents = original.events;
      assert.equal(originalEvents.filter(row => row.event.event_type === 'message.user').length, 1);
      await input.fill('先去官方客户端核对登录；保留这份草稿');
      await authPage.reload();
      await guidance.waitFor();
      assert.equal(await input.inputValue(), '先去官方客户端核对登录；保留这份草稿');
      const restored = await authPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
      assert.deepEqual(restored.sessions[0], originalSession);
      assert.deepEqual(restored.events, originalEvents, 'reloading an authentication failure must not resend');
      assert.equal(restored.executionAccess[originalSession.session_id], mode);
      for (const theme of ['light', 'dark']) {
        await authPage.emulateMedia({ colorScheme: theme });
        for (const width of [320, 1024]) {
          await authPage.setViewportSize({ width, height: 768 });
          await guidance.scrollIntoViewIfNeeded();
          const bounds = await errorPanel.evaluate(element => {
            const { left, right, top, bottom } = element.getBoundingClientRect();
            return { left, right, top, bottom, viewport: [innerWidth, innerHeight],
              pageOverflow: document.documentElement.scrollWidth > innerWidth,
              panelOverflow: element.scrollWidth > element.clientWidth + 1 };
          });
          assert(!bounds.pageOverflow && !bounds.panelOverflow);
          assert(bounds.left >= 0 && bounds.right <= width + 1);
          const screenshot = resolve(evidence, `harness-auth-${mode}-${theme}-${width}.png`);
          await authPage.screenshot({ path: screenshot });
          harnessAuthGeometry.push({ mode, theme, width, ...bounds, screenshot });
        }
      }
    } finally { await context.close(); }
  }
  writeFileSync(resolve(evidence, 'harness-auth-geometry.json'), JSON.stringify({ kind: 'browser-fixture-only', geometry: harnessAuthGeometry }, null, 2));
  await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).waitFor();
  await settingsPage.keyboard.press('Escape');
  await settingsPanel.waitFor({ state: 'detached' });
  await waitForSessionFocus(settingsPage);
  await showSessionDetails(settingsPage);
  await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).waitFor();
  await settingsPage.keyboard.press('Escape');
  await settingsPanel.waitFor({ state: 'detached' });
  await waitForSessionFocus(settingsPage);
  assert.equal(await settingsPage.getByRole('textbox', { name: '消息', exact: true }).inputValue(), '设置读取保留草稿');
  assert.equal(await settingsPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-settings-reads')).length), 2);
  await settingsPage.goto(`${url}?settings-error=1`);
  await showSessionDetails(settingsPage);
  await settingsPanel.getByRole('status').filter({ hasText: '暂时无法取得模型设置' }).waitFor();
  await settingsPanel.getByRole('button', { name: '刷新设置' }).click();
  await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).waitFor();
  await settingsPage.goto(`${url}?settings-unknown=1`);
  await showSessionDetails(settingsPage);
  await settingsPanel.getByRole('status').filter({ hasText: '暂时无法取得模型设置' }).waitFor();
  assert.equal(await settingsPanel.getByText('执行器尚未报告', { exact: true }).count(), 2);
  await settingsPage.screenshot({ path: resolve(evidence, 'native-model-settings-unavailable-fixture.png') });
  await settingsPage.goto(`${url}?settings-mismatch=1`);
  await showSessionDetails(settingsPage);
  await settingsPanel.getByRole('status').filter({ hasText: '暂时无法取得模型设置' }).waitFor();
  assert.equal(await settingsPanel.locator('dd').count(), 2, 'a mismatched response may not add model facts');
  await settingsPage.goto(`${url}?settings-delayed=1`);
  await settingsPage.evaluate(() => sessionStorage.removeItem('fixture-settings-reads'));
  await showSessionDetails(settingsPage);
  await settingsPanel.getByRole('status').filter({ hasText: '读取执行器设置' }).waitFor();
  await settingsPage.getByRole('button', { name: '新建对话' }).click();
  await settingsPanel.waitFor({ state: 'detached' });
  assert.equal(await settingsPanel.count(), 0);
  await prepareConversation(settingsPage);
  await showSessionDetails(settingsPage);
  await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).waitFor();
  await settingsPage.evaluate(() => window.dispatchEvent(new Event('fixture-settle-settings')));
  assert.equal(await settingsPanel.getByText('最近实际使用', { exact: true }).count(), 0);
  assert.equal(await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).count(), 1);
  const settingsBackend = await settingsPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.equal(settingsBackend.sessions.length, 2);
  assert.equal(settingsBackend.events.length, 0, 'reading settings cannot submit model turns');
  await settingsContext.close();

  const claudeContext = await browser.newContext();
  const claudePage = await claudeContext.newPage();
  claudePage.on('pageerror', error => errors.push(error.message));
  await claudePage.goto(`${url}?settings-unknown=1`);
  await selectExecutor(claudePage, 'personal.claude');
  await prepareConversation(claudePage);
  await showSessionDetails(claudePage);
  const claudeSettings = claudePage.getByRole('region', { name: '会话详情', exact: true });
  await claudeSettings.getByText('仅限本轮选中的工作区文件，可设为只读或可修改。', { exact: true }).waitFor();
  await claudeSettings.getByText('Claude Code', { exact: true }).waitFor();
  assert.equal(await claudeSettings.getByText('当前模型配置', { exact: true }).count(), 0);
  assert.equal(await claudeSettings.getByRole('combobox').count(), 0);
  assert.equal(await claudeSettings.locator('.is-error').count(), 0);
  await claudePage.keyboard.press('Escape');
  await (await attachmentButton(claudePage, '选择只读文件')).click();
  await claudePage.getByText('只读：tests/合成文件.txt', { exact: true }).waitFor();
  await claudePage.getByRole('button', { name: '清除选择' }).click();
  assert.equal(await claudePage.getByText('只读：tests/合成文件.txt', { exact: true }).count(), 0);
  await (await attachmentButton(claudePage, '选择可修改文件')).click();
  await claudePage.getByText('允许读取及修改：tests/合成文件.txt', { exact: true }).waitFor();
  await showSessionDetails(claudePage);
  await claudePage.getByRole('region', { name: '会话详情' }).getByText('Claude Code', { exact: true }).waitFor();
  await claudePage.keyboard.press('Escape');
  await claudePage.getByRole('textbox', { name: '消息', exact: true }).fill('Claude Code 轮次');
  await claudePage.getByRole('button', { name: '发送', exact: true }).click();
  await claudePage.getByRole('button', { name: '停止本轮', exact: true }).click();
  assert.match(await claudePage.evaluate(() => sessionStorage.getItem('fixture-last-file-grant')), /^[\da-f-]{36}$/);
  await claudePage.getByText('本轮已停止', { exact: true }).waitFor();
  await claudePage.reload();
  const existingExecutor = claudePage.locator('summary[aria-label="切换对话执行器"]');
  assert.match(await existingExecutor.getAttribute('title'), /Claude Code/, 'the existing executor trigger exposes the executor name');
  await existingExecutor.click();
  await claudePage.getByRole('group', { name: '切换对话执行器' }).getByText('此会话的执行器暂不支持切换。').waitFor();
  await existingExecutor.press('Escape');
  assert.equal(await executorTrigger(claudePage).count(), 0, 'draft settings appear only in a new draft');
  await claudePage.getByText('本轮已停止', { exact: true }).waitFor();
  const claudeBackend = await claudePage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.equal(claudeBackend.sessions[0].runtime_provider, 'personal.claude');
  assert.deepEqual(claudeBackend.interrupted, [claudeBackend.events[0].event.turn_id]);
  await claudePage.goto(`${url}?claude-auth-error=1`);
  await claudePage.getByRole('textbox', { name: '消息', exact: true }).fill('认证错误后保留会话');
  await claudePage.getByRole('button', { name: '发送', exact: true }).click();
  await claudePage.getByText('Claude Code 未通过认证，请在原客户端检查登录后重试。', { exact: true }).waitFor();
  assert.equal(await claudePage.evaluate(() => sessionStorage.getItem('fixture-last-file-grant')), '');
  assert.equal(await claudePage.getByRole('textbox', { name: '消息', exact: true }).isEnabled(), true);
  const lossBefore = await claudePage.evaluate(() => {
    const key = 'managed-conversation-browser-backend';
    const backend = JSON.parse(localStorage.getItem(key));
    const terminal = backend.events.findLast(row => row.event.event_type === 'turn.failed');
    terminal.event.payload = { outcome: 'unknown', origin: 'host_observation', native_outcome: 'unknown' };
    const index = backend.events.indexOf(terminal);
    backend.events.splice(index, 0, ...Array.from({ length: 240 }, (_, i) => ({ ...terminal, event: { ...terminal.event, provider_event_id: `loss-history-${i}`, event_type: 'message.assistant', payload: { content: `合成历史 ${i}` } } })));
    backend.events.forEach((row, i) => { row.sequence = i + 1; });
    localStorage.setItem(key, JSON.stringify(backend));
    const uiKey = 'workspace-conversation-ui.v1:fixture-project';
    const ui = JSON.parse(localStorage.getItem(uiKey));
    ui.reading = { [terminal.session_id]: { follow: false, top: 0, anchor: 2, offset: 0 } };
    localStorage.setItem(uiKey, JSON.stringify(ui));
    return backend.events.length;
  });
  await claudePage.reload();
  await claudePage.getByRole('status').filter({ hasText: '连接中断，回复暂不可用' }).waitFor();
  assert.equal(await claudePage.getByRole('button', { name: '停止本轮', exact: true }).count(), 0);
  assert.ok(await claudePage.locator('[data-sequence]').evaluateAll(elements => Math.max(...elements.map(e => Number(e.getAttribute('data-sequence'))))) < lossBefore, 'unknown control state remains visible outside the loaded history window');
  await claudePage.getByRole('textbox', { name: '消息', exact: true }).fill('核对结果后才发送的新草稿');
  assert.equal(await claudePage.getByRole('button', { name: '发送', exact: true }).isEnabled(), true);
  assert.equal(await claudePage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).events.length), lossBefore, 'recovery never sends a model request');
  await claudePage.goto(`${url}?file-outside-workspace=1`);
  await (await attachmentButton(claudePage, '选择只读文件')).click();
  await claudePage.getByText('请选择当前会话目录内的普通文件。', { exact: true }).waitFor();
  await claudeContext.close();

  const imageUnsupportedContext = await browser.newContext();
  const imageUnsupportedPage = await imageUnsupportedContext.newPage();
  imageUnsupportedPage.on('pageerror', error => errors.push(error.message));
  await imageUnsupportedPage.goto(`${url}?image-unsupported=1`);
  await selectExecutor(imageUnsupportedPage, 'personal.codex');
  await prepareConversation(imageUnsupportedPage);
  await permissionTrigger(imageUnsupportedPage).waitFor();
  await imageUnsupportedPage.getByRole('textbox', { name: '消息', exact: true }).waitFor();
  assert.equal(await imageUnsupportedPage.locator('.workspace-conversation-attachments').count(), 0, 'reported image-unavailable sessions hide native image controls');
  assert.equal(await imageUnsupportedPage.getByRole('button', { name: '选择图片' }).count(), 0);
  await imageUnsupportedContext.close();

  const imageCapabilityMismatchContext = await browser.newContext();
  const imageCapabilityMismatchPage = await imageCapabilityMismatchContext.newPage();
  imageCapabilityMismatchPage.on('pageerror', error => errors.push(error.message));
  await imageCapabilityMismatchPage.goto(`${url}?image-capability-mismatch=1`);
  await selectExecutor(imageCapabilityMismatchPage, 'acp.deepseek-harness');
  await prepareConversation(imageCapabilityMismatchPage);
  await permissionTrigger(imageCapabilityMismatchPage).waitFor();
  await imageCapabilityMismatchPage.getByRole('textbox', { name: '消息', exact: true }).waitFor();
  assert.equal(await imageCapabilityMismatchPage.getByRole('button', { name: '选择图片', exact: true }).count(), 0, 'non-Codex image capability reports never expose the native image picker');
  assert.equal(await imageCapabilityMismatchPage.locator('.workspace-conversation-attachments').count(), 0, 'unsupported native image controls stay hidden');
  await imageCapabilityMismatchPage.evaluate(() => {
    const input = document.querySelector('textarea[aria-label="消息"]');
    if (!(input instanceof HTMLTextAreaElement)) throw new Error('message input missing');
    const file = new File(['fixture'], '截图.png', { type: 'image/png' });
    const transfer = new DataTransfer();
    transfer.items.add(file);
    input.dispatchEvent(new ClipboardEvent('paste', { bubbles: true, clipboardData: transfer }));
  });
  await imageCapabilityMismatchPage.getByText('此会话不能粘贴图片。', { exact: true }).waitFor();
  assert.equal(await imageCapabilityMismatchPage.evaluate(() => sessionStorage.getItem('fixture-last-image-grant')), null, 'non-Codex image paste never creates a grant');
  await imageCapabilityMismatchContext.close();

  const imageCancelContext = await browser.newContext();
  const imageCancelPage = await imageCancelContext.newPage();
  imageCancelPage.on('pageerror', error => errors.push(error.message));
  await imageCancelPage.goto(`${url}?image-cancel=1`);
  await selectExecutor(imageCancelPage, 'personal.codex');
  await prepareConversation(imageCancelPage);
  await (await attachmentButton(imageCancelPage, '选择图片')).click();
  await imageCancelPage.getByRole('textbox', {name:'消息', exact:true}).waitFor();
  assert.equal(await imageCancelPage.getByRole('button', { name: '移除图片' }).count(), 0);
  assert.equal(await imageCancelPage.evaluate(() => sessionStorage.getItem('fixture-last-image-grant')), null);
  await imageCancelContext.close();

  const imageContext = await browser.newContext();
  const imagePage = await imageContext.newPage();
  imagePage.on('pageerror', error => errors.push(error.message));
  await imagePage.goto(url);
  await selectExecutor(imagePage, 'personal.codex');
  await prepareConversation(imagePage);
  await (await attachmentButton(imagePage, '选择图片')).click();
  await imagePage.getByTitle('diagram.png', { exact: true }).waitFor();
  const oldSessionGrant = await imagePage.evaluate(() => sessionStorage.getItem('fixture-last-selected-image-grant'));
  await imagePage.getByRole('button', { name: '新建对话' }).click();
  assert.equal(await imagePage.getByTitle('diagram.png', {exact:true}).count(), 0);
  await imagePage.locator('[data-session-row]').filter({hasText:/./}).first().click();
  await imagePage.getByTitle('diagram.png', {exact:true}).waitFor();
  assert.equal(await imagePage.evaluate(id => JSON.parse(sessionStorage.getItem('fixture-released-image-grants') || '[]').includes(id), oldSessionGrant), false);
  await imagePage.getByRole('button', { name: '新建对话' }).click();
  await prepareConversation(imagePage);
  await (await attachmentButton(imagePage, '选择图片')).click();
  await imagePage.getByTitle('diagram.png', { exact: true }).waitFor();
  const clearedGrant = await imagePage.evaluate(() => sessionStorage.getItem('fixture-last-selected-image-grant'));
  await imagePage.getByRole('button', { name: '移除图片' }).click();
  await imagePage.waitForFunction(id => JSON.parse(sessionStorage.getItem('fixture-released-image-grants') || '[]').includes(id), clearedGrant);
  assert.equal(await imagePage.getByTitle('diagram.png', { exact: true }).count(), 0);
  await (await attachmentButton(imagePage, '选择图片')).click();
  await imagePage.getByTitle('diagram.png', { exact: true }).waitFor();
  const sentGrant = await imagePage.evaluate(() => sessionStorage.getItem('fixture-last-selected-image-grant'));
  await imagePage.getByRole('textbox', { name: '消息', exact: true }).fill('分析这张合成图片');
  await imagePage.getByRole('button', { name: '发送', exact: true }).click();
  await imagePage.getByText('包含 1 张图片', { exact: true }).waitFor();
  assert.equal(await imagePage.evaluate(() => sessionStorage.getItem('fixture-last-image-grant')), sentGrant);
  assert.equal(await imagePage.getByRole('button', { name: '移除图片' }).count(), 0);
  const imageBackend = await imagePage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.equal(imageBackend.events.find(event => event.event.event_type === 'message.user').event.payload.image_count, 1);
  assert.equal(JSON.stringify(imageBackend).includes('base64'), false);
  await imageContext.close();

  const imageErrorContext = await browser.newContext();
  const imageErrorPage = await imageErrorContext.newPage();
  imageErrorPage.on('pageerror', error => errors.push(error.message));
  await imageErrorPage.goto(`${url}?image-error=1`);
  await selectExecutor(imageErrorPage, 'personal.codex');
  await prepareConversation(imageErrorPage);
  await (await attachmentButton(imageErrorPage, '选择图片')).click();
  await imageErrorPage.getByText('图片必须位于当前项目工作区内。', { exact: true }).waitFor();
  assert.equal(await imageErrorPage.getByRole('button', { name: '移除图片' }).count(), 0);
  await imageErrorContext.close();

  const handoff = await browser.newPage({ viewport: { width: 1013, height: 675 } });
  handoff.on('pageerror', error => errors.push(error.message));
  handoff.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  const nextRequest = '  保留开头的空格\n以及这一行。  ';
  await handoff.addInitScript(() => {
    const key = 'managed-conversation-browser-backend';
    if (localStorage.getItem(key)) return;
    const session = (id, runtime_provider, project_id = 'fixture-project') => ({ session_id: id, runtime_provider, project_id, workspace_ref: 'C:/fixture/项目目录', provider_session_id: `native-${id}` });
    const sid = 'managed:handoff-source';
    const events = [];
    const row = (event_type, turn_id, payload = {}) => events.push({ session_id: sid, sequence: events.length + 1, observed_at: '1794981081', event: { provider_event_id: String(events.length + 1), turn_id, event_type, payload } });
    row('turn.started', 'previous');
    row('message.user', 'previous', { content: '旧的超长请求：' + '超长内容'.repeat(4200) });
    row('turn.completed', 'previous');
    row('turn.started', 'proven-turn');
    row('message.user', 'proven-turn', { content: '已核实的来源请求', image_count: 1 });
    row('tool.completed', 'proven-turn', { label: 'PRIVATE_TOOL_STATE' });
    row('message.assistant', 'proven-turn', { content: '这是已完成的原始回复。' });
    row('turn.completed', 'proven-turn');
    row('turn.started', 'unfinished');
    row('message.user', 'unfinished', { content: 'PRIVATE_UNSETTLED_TEXT' });
    localStorage.setItem(key, JSON.stringify({ events, receipts: {}, interrupted: [], sessions: [session(sid, 'personal.codex'), session('managed:handoff-dsh', 'acp.deepseek-harness'), session('managed:handoff-claude', 'personal.claude'), session('managed:handoff-foreign', 'personal.claude', 'other-project')], organization: { [sid]: { title: '源会话' }, 'managed:handoff-dsh': { title: '交接目标' }, 'managed:handoff-claude': { title: '已有草稿的目标' }, 'managed:handoff-foreign': { title: '其他项目目标' } } }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: sid, drafts: { 'managed:handoff-claude': '已有草稿，不能覆盖' }, reading: {} }));
  });
  await handoff.goto(url);
  await handoff.getByRole('textbox', { name: '消息', exact: true }).waitFor();
  await (await sessionAction(handoff, '交接到另一对话')).click();
  const handoffDialog = handoff.getByRole('dialog', { name: '交接到另一对话' });
  const target = handoffDialog.getByRole('combobox', { name: '目标对话' });
  const stage = handoffDialog.getByRole('button', { name: '放入目标草稿' });
  await target.waitFor();
  assert.equal(await target.locator('option').count(), 3, 'same project only; foreign and source are not destinations');
  assert.equal(await stage.isDisabled(), true);
  await target.selectOption('managed:handoff-claude');
  await handoffDialog.getByRole('textbox', { name: '新请求' }).fill(nextRequest);
  let portableText = await handoffDialog.locator('pre').textContent();
  assert.ok(portableText.includes('轮次 proven-turn') && portableText.includes('这是已完成的原始回复。') && portableText.includes('原文见源会话'));
  assert.ok(portableText.endsWith(`新请求：\n${nextRequest}`));
  for (const excluded of ['超长内容', 'PRIVATE_UNSETTLED_TEXT', 'PRIVATE_TOOL_STATE', 'image_count', 'provider_session_id']) assert.equal(portableText.includes(excluded), false);
  await stage.click();
  await handoffDialog.getByRole('alert').filter({ hasText: '目标已有草稿' }).waitFor();
  await target.selectOption('managed:handoff-dsh');
  await handoff.evaluate(() => sessionStorage.setItem('fixture-pending-input', JSON.stringify({ 'managed:handoff-dsh': ['question'] })));
  await stage.click();
  await handoffDialog.getByRole('alert').filter({ hasText: '目标会话仍在运行、等待处理' }).waitFor();
  await handoff.evaluate(() => {
    sessionStorage.removeItem('fixture-pending-input');
    localStorage.setItem('workspace-conversation-pending.v1:fixture-project', JSON.stringify({ operation: 'send', request_id: 'unknown-target-receipt', session_id: 'managed:handoff-dsh', content: '旧请求' }));
  });
  await stage.click();
  await handoffDialog.getByRole('alert').filter({ hasText: '目标会话有投递待核对' }).waitFor();
  await handoff.evaluate(() => localStorage.removeItem('workspace-conversation-pending.v1:fixture-project'));
  await handoff.evaluate(() => window.dispatchEvent(new Event('fixture-append-history')));
  await stage.click();
  await handoffDialog.getByRole('alert').filter({ hasText: '交接内容有更新' }).waitFor();
  assert.equal(await handoffDialog.locator('pre').textContent(), portableText);
  await handoffDialog.getByRole('button', { name: '重新读取', exact: true }).click();
  await target.waitFor();
  const updatedPreview = await handoffDialog.locator('pre').textContent();
  assert.notEqual(updatedPreview, portableText);
  assert.equal(updatedPreview.includes('读取旧页期间到达的新消息'), false);
  portableText = updatedPreview;
  await target.selectOption('managed:handoff-claude');
  await target.selectOption('managed:handoff-dsh');
  const previewFit = await handoffDialog.evaluate(element => {
    const { left, right, top, bottom } = element.getBoundingClientRect();
    return left >= 0 && top >= 0 && right <= innerWidth && bottom <= innerHeight;
  });
  assert.ok(previewFit, 'handoff preview fits a compact window');
  await handoff.screenshot({ path: resolve(evidence, 'handoff-preview.png') });
  await stage.click();
  await handoff.getByText('已放入目标草稿，确认后可发送。').waitFor();
  const targetDraft = handoff.getByRole('textbox', { name: '消息', exact: true });
  assert.equal(await targetDraft.inputValue(), portableText);
  const savedUi = await handoff.evaluate(() => JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project')));
  const savedBackend = await handoff.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.equal(savedUi.selectedSessionId, 'managed:handoff-dsh');
  assert.equal(await persistedDraft(handoff, 'managed:handoff-claude'), '已有草稿，不能覆盖');
  assert.deepEqual(savedBackend.receipts, {});
  assert.equal(savedBackend.events.every(row => row.session_id === 'managed:handoff-source'), true);
  await handoff.reload();
  await targetDraft.waitFor();
  assert.equal(await targetDraft.inputValue(), portableText);
  await showSessionDetails(handoff);
  const capabilityEntryGeometry = await handoff.getByText('详细能力', { exact: true }).evaluate(element => {
    const rect = element.getBoundingClientRect();
    const container = element.closest('.workspace-conversation-settings').getBoundingClientRect();
    return { top: rect.top, bottom: rect.bottom, paneTop: container.top, paneBottom: container.bottom, hit: element.contains(document.elementFromPoint((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2)) };
  });
  assert.ok(capabilityEntryGeometry.top >= capabilityEntryGeometry.paneTop && capabilityEntryGeometry.bottom <= capabilityEntryGeometry.paneBottom && capabilityEntryGeometry.hit, 'capability entry is visible and clickable before scrolling');
  await handoff.getByText('详细能力', { exact: true }).click();
  await handoff.getByRole('listitem').filter({ hasText: '可将文字交接为同项目的另一条对话草稿。' }).waitFor();
  await handoff.close();

  const reviewContext = await browser.newContext({ permissions: ['clipboard-read', 'clipboard-write'], viewport: { width: 1200, height: 850 } });
  const fileReview = await reviewContext.newPage();
  fileReview.on('pageerror', error => errors.push(error.message));
  fileReview.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await fileReview.addInitScript(() => {
    const key = 'managed-conversation-browser-backend';
    if (localStorage.getItem(key)) return;
    const sid = 'managed:file-review';
    const hash = 'a'.repeat(64);
    const evidence = { version: 1, kind: 'file_change', origin: 'host_file_tool', path: 'src/合成.py',
      before_sha256: 'b'.repeat(64), after_sha256: hash, unified_diff: "--- a/src/合成.py\n+++ b/src/合成.py\n@@ -1,1 +1,1 @@\n-VALUE = 1\n+VALUE = '<img src=x onerror=alert(1)>'\n",
      truncated: false, removed_lines: 1, added_lines: 1, check: { kind: 'file_readback', outcome: 'succeeded', sha256: hash } };
    const events = [];
    const row = (event_type, payload = {}, session_id = sid) => events.push({ session_id, sequence: events.filter(row => row.session_id === session_id).length + 1, observed_at: '1794981081',
      event: { provider_event_id: `${session_id}-${events.length}`, turn_id: 'review-turn', event_type, payload } });
    row('turn.started');
    row('message.user', { content: '文件审阅合成会话' });
    row('tool.started', { activity_id: 'write-1', label: '修改文件 · src/合成.py' });
    row('tool.completed', { activity_id: 'write-1', outcome: 'succeeded', review: evidence });
    row('tool.completed', { activity_id: 'legacy', label: '旧文件活动', outcome: 'succeeded' });
    row('tool.completed', { activity_id: 'bad', label: '损坏证据', outcome: 'succeeded', review: { ...evidence, check: { ...evidence.check, sha256: 'c'.repeat(64) } } });
    row('tool.completed', { activity_id: 'failed', label: '失败的写入', outcome: 'failed', review: evidence });
    row('turn.completed');
    row('message.user', { content: '其他审阅会话' }, 'managed:other-review');
    row('tool.completed', { label: '其他文件变更', outcome: 'succeeded', review: { ...evidence, path: 'other.py', unified_diff: '', before_sha256: hash, removed_lines: 0, added_lines: 0 } }, 'managed:other-review');
    localStorage.setItem(key, JSON.stringify({ events, receipts: {}, interrupted: [], sessions: [sid, 'managed:other-review'].map(session_id => ({
      session_id, runtime_provider: 'personal.claude', project_id: 'fixture-project', workspace_ref: 'C:/fixture/项目目录', provider_session_id: `native-${session_id}`
    })) }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: sid, drafts: {}, reading: {} }));
  });
  await fileReview.goto(url);
  const disclosure = fileReview.locator('.managed-tool-result > summary');
  await disclosure.waitFor();
  assert.equal(await disclosure.count(), 1, 'only a successful verified tool completion receives review controls');
  assert.equal(await fileReview.locator('.managed-file-review').count(), 0, 'file evidence is mounted on request');
  await disclosure.focus();
  await disclosure.press('Enter');
  const transcript = fileReview.locator('.workspace-conversation-transcript');
  const resultRegion = transcript.getByRole('region', { name: 'src/合成.py 的文件变更', exact: true });
  await resultRegion.getByText('文件回读校验通过').waitFor();
  await resultRegion.getByText('已核对写入内容；未运行语法检查或测试。', { exact: true }).waitFor();
  const observedDiff = await resultRegion.locator('pre').textContent();
  assert.ok(observedDiff.includes("-VALUE = 1\n+VALUE = '<img src=x onerror=alert(1)>'\n"));
  assert.equal(await resultRegion.locator('img').count(), 0, 'diff is escaped literal content');
  await fileReview.screenshot({ path: resolve(evidence, 'file-review-desktop.png') });
  await resultRegion.getByRole('button', { name: '复制差异', exact: true }).click();
  // The Windows clipboard normalizes LF to CRLF; compare the text rather than
  // claiming that clipboard transport preserves file bytes.
  assert.equal((await fileReview.evaluate(() => navigator.clipboard.readText())).replace(/\r\n/g, '\n'), observedDiff.replace(/\r\n/g, '\n'));
  await fileReview.setViewportSize({ width: 1013, height: 675 });
  const reviewGeometry = await resultRegion.evaluate(element => {
    const rect = element.getBoundingClientRect();
    return { left: rect.left, right: rect.right, width: rect.width, overflow: document.documentElement.scrollWidth > innerWidth };
  });
  assert.ok(reviewGeometry.left >= 0 && reviewGeometry.right <= 1024 && !reviewGeometry.overflow);
  await fileReview.getByRole('textbox', { name: '消息', exact: true }).fill('审阅时仍能写中文草稿');
  const reviewComposer = await composerBounds(fileReview.getByRole('button', { name: '发送', exact: true }));
  assert.ok(reviewComposer.inside && reviewComposer.hit, 'an expanded diff never pushes the composer outside the compact window');
  await fileReview.screenshot({ path: resolve(evidence, 'file-review-compact.png') });
  await fileReview.setViewportSize({ width: 1440, height: 850 });
  const otherSession = fileReview.locator('.conversation-session-link').filter({ hasText: '其他审阅会话' });
  await fileReview.waitForFunction(() => !document.querySelector('.workspace-conversations-body')?.classList.contains('is-single-pane'));
  if (!(await otherSession.isVisible())) await fileReview.getByRole('button', { name: '对话列表', exact: true }).click();
  await otherSession.click();
  const otherDisclosure = fileReview.locator('.managed-tool-result > summary');
  await otherDisclosure.waitFor();
  assert.equal(await fileReview.locator('.workspace-conversation-transcript .managed-file-review').count(), 0, 'review expansion state never crosses sessions with equal sequence numbers');
  await otherDisclosure.click();
  await fileReview.getByText('文件内容未变化。', { exact: true }).waitFor();
  await fileReview.reload();
  assert.equal(await fileReview.locator('.workspace-conversation-transcript .managed-file-review').count(), 0, 'reload defaults to a spacious collapsed transcript');
  await reviewContext.close();

  const nativeContext = await browser.newContext({ viewport: { width: 1200, height: 850 } });
  const nativeEdit = await nativeContext.newPage();
  nativeEdit.on('pageerror', error => errors.push(error.message));
  nativeEdit.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await nativeEdit.addInitScript(() => {
    const sid = 'managed:native-edit';
    const review = { version: 1, kind: 'file_edit', origin: 'native_tool_result', path: 'src/原生编辑.py',
      fragments: [{ old_text: 'VALUE = 1', new_text: "VALUE = '<img src=x onerror=alert(1)>'" }], truncated: false };
    const events = [
      ['message.user', { content: '原生编辑审阅' }],
      ['tool.started', { activity_id: 'edit-native', label: 'edit' }],
      ['tool.completed', { activity_id: 'edit-native', outcome: 'succeeded', review }],
      ['tool.completed', { activity_id: 'failed', label: '失败编辑', outcome: 'failed', review }],
      ['tool.completed', { activity_id: 'invalid', label: '越界元数据', outcome: 'succeeded', review: { ...review, path: '../private' } }],
      ['turn.completed', {}],
    ].map(([event_type, payload], index) => ({ session_id: sid, sequence: index + 1, observed_at: '1',
      event: { provider_event_id: `native-edit-${index}`, turn_id: 'native-turn', event_type, payload } }));
    localStorage.setItem('managed-conversation-browser-backend', JSON.stringify({ events, receipts: {}, interrupted: [],
      sessions: [{ session_id: sid, runtime_provider: 'personal.claude', project_id: 'fixture-project', workspace_ref: 'C:/fixture/项目目录', provider_session_id: 'native-edit' }] }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: sid, drafts: {}, reading: {} }));
  });
  await nativeEdit.goto(url);
  const nativeDisclosure = nativeEdit.locator('.managed-tool-result > summary');
  await nativeDisclosure.waitFor();
  assert.equal(await nativeDisclosure.count(), 1, 'failed or invalid native results never receive successful review');
  assert.equal(await nativeEdit.locator('.workspace-conversation-transcript .managed-file-review').count(), 0);
  await nativeDisclosure.focus();
  await nativeDisclosure.press('Enter');
  const nativeRegion = nativeEdit.getByRole('region', { name: 'src/原生编辑.py 的编辑结果', exact: true });
  await nativeRegion.getByText('以下片段由执行器在编辑后返回；未运行检查或测试。', { exact: true }).waitFor();
  assert.equal(await nativeRegion.locator('.managed-file-review-hashes').count(), 0);
  assert.equal(await nativeRegion.locator('img').count(), 0);
  assert.equal(await nativeRegion.locator('pre').first().textContent(), 'VALUE = 1');
  assert.equal(await nativeRegion.locator('pre').last().textContent(), "VALUE = '<img src=x onerror=alert(1)>'");
  await nativeEdit.screenshot({ path: resolve(evidence, 'native-edit-desktop.png') });
  await nativeEdit.setViewportSize({ width: 1013, height: 675 });
  await nativeEdit.getByRole('textbox', { name: '消息', exact: true }).fill('原生结果展开后继续写中文');
  const nativeComposer = await composerBounds(nativeEdit.getByRole('button', { name: '发送', exact: true }));
  assert.ok(nativeComposer.inside && nativeComposer.hit, 'native fragments leave the compact composer operable');
  const nativeGeometry = await nativeRegion.evaluate(element => {
    const rect = element.getBoundingClientRect();
    return { left: rect.left, right: rect.right, overflow: document.documentElement.scrollWidth > innerWidth };
  });
  assert.ok(nativeGeometry.left >= 0 && nativeGeometry.right <= 1024 && !nativeGeometry.overflow);
  await nativeEdit.screenshot({ path: resolve(evidence, 'native-edit-compact.png') });
  await nativeDisclosure.click();
  await nativeEdit.locator('.managed-file-review').waitFor({ state: 'detached' });
  assert.equal(await nativeEdit.locator('.workspace-conversation-transcript .managed-file-review').count(), 0);
  await nativeContext.close();

  const resultsPage = await browser.newPage({ viewport: { width: 1013, height: 675 } });
  resultsPage.on('pageerror', error => errors.push(error.message));
  await resultsPage.addInitScript(() => {
    if (window.top !== window) return;
    const sid = 'managed:result-fixture';
    const patchReview = { version: 1, kind: 'native_patch', origin: 'codex',
      changes: [{ path: 'src/合成.cjs', operation: 'update', diff: '@@ -1 +1 @@\n-before\n+after' },
        { path: 'config/审阅.json', operation: 'delete', diff: '@@ -1 +0,0 @@\n-old config' }], truncated: false };
    const checkReview = { version: 1, kind: 'command_result', origin: 'codex',
      command: 'node --check fixture.cjs', cwd: '.', output: '<img src=x onerror=alert(1)>', exit_code: 7, truncated: false };
    const dshReview = { ...checkReview, origin: 'dsh', exit_code: null, output: '[exit code: 7]' };
    const claudeReview = { ...checkReview, origin: 'claude', cwd: null, command: 'printf claude-evidence', exit_code: null, output: '[exit code: 0]\n<img src=x>' };
    const events = [
      ['message.user', { content: '查看实际修改后的命令结果' }],
      ['tool.started', { label: '文件变更', activity_id: 'patch' }],
      ['tool.completed', { activity_id: 'patch', outcome: 'succeeded', review: patchReview }],
      ['tool.completed', { activity_id: 'failed-check', outcome: 'failed', review: checkReview }],
      ['tool.completed', { activity_id: 'unknown-check', outcome: 'succeeded', review: dshReview }],
      ['tool.completed', { activity_id: 'claude-check', label: 'Claude 命令', outcome: 'succeeded', review: claudeReview }],
      ['tool.completed', { activity_id: 'claude-fake-exit', outcome: 'succeeded', review: { ...claudeReview, exit_code: 0 } }],
      ['tool.completed', { activity_id: 'claude-fake-cwd', outcome: 'succeeded', review: { ...claudeReview, cwd: '.' } }],
    ].map(([event_type, payload], index) => ({ session_id: sid, sequence: index + 1, observed_at: '1',
      event: { provider_event_id: String(index), turn_id: 'result-turn', event_type, payload } }));
    if (new URLSearchParams(location.search).has('result-sidebar')) {
      for (const [index, [name, artifact_id]] of [
        ['构建报告', 'artifact-fixture'],
        ['发布记录', 'artifact-markdown'],
        ['构建配置', 'artifact-code'],
        ['构建截图', 'artifact-image'],
      ].entries()) {
        events.push({ ...events[0], sequence: 9 + index, event: {
          ...events[0].event, event_type: 'host.workflow_artifact', provider_event_id: 'host:workflow-artifact:' + artifact_id,
          payload: { artifact: { name, workflow_id: 'build', run_id: 'run-fixture', artifact_id, sha256: 'a'.repeat(64) } },
        } });
      }
    }
    localStorage.setItem('managed-conversation-browser-backend', JSON.stringify({ events, receipts: {}, interrupted: [],
      sessions: [{ session_id: sid, runtime_provider: 'personal.codex', project_id: 'fixture-project', workspace_ref: 'C:/fixture/项目目录', provider_session_id: 'fixture' }] }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: sid, drafts: {}, reading: {} }));
  });
  await resultsPage.goto(url);
  const results = resultsPage.locator('.managed-tool-result > summary');
  await results.first().waitFor();
  assert.equal(await results.count(), 4, 'invalid Claude exit/cwd evidence is not rendered as a review');
  assert.equal(await resultsPage.locator('.workspace-conversation-transcript .managed-file-review').count(), 0);
  await results.filter({ hasText: '文件变更' }).click();
  const patchRegion = resultsPage.getByRole('region', { name: '原生文件变更' });
  await patchRegion.getByText('+after', { exact: true }).waitFor();
  await results.filter({ hasText: '文件变更' }).click();
  await patchRegion.waitFor({ state: 'detached' });
  await results.filter({ hasText: '失败' }).click();
  const commandRegion = resultsPage.getByRole('region', { name: '命令结果' });
  await commandRegion.getByText('退出码 7', { exact: true }).waitFor();
  assert.equal(await commandRegion.locator('img').count(), 0);
  assert.equal(await commandRegion.locator('pre').last().textContent(), '<img src=x onerror=alert(1)>');
  const resultsInput = resultsPage.getByRole('textbox', { name: '消息', exact: true });
  await resultsInput.fill('检查结果展开时继续输入');
  const resultsComposer = await composerBounds(resultsPage.getByRole('button', { name: '发送', exact: true }));
  assert.ok(resultsComposer.inside && resultsComposer.hit);
  await resultsPage.screenshot({ path: resolve(evidence, 'native-command-compact.png') });
  await results.filter({ hasText: '失败' }).click();
  await commandRegion.waitFor({ state: 'detached' });
  await results.filter({ hasText: '退出码未知' }).first().click();
  await commandRegion.getByText('退出码未知', { exact: true }).waitFor();
  assert.equal(await commandRegion.locator('pre').last().textContent(), '[exit code: 7]');
  await results.filter({ hasText: '退出码未知' }).first().click();
  await commandRegion.waitFor({ state: 'detached' });
  await results.filter({ hasText: '退出码未知' }).last().click();
  await commandRegion.getByText('退出码未知', { exact: true }).waitFor();
  assert.equal(await commandRegion.locator('pre').last().textContent(), '[exit code: 0]\n<img src=x>');
  assert.equal(await commandRegion.locator('img').count(), 0);
  await resultsPage.screenshot({ path: resolve(evidence, 'claude-command-unknown-exit.png') });
  const sidebarAction = resultsPage.getByRole('button', { name: '在右侧查看结果', exact: true });
  assert.equal(await sidebarAction.count(), 1, 'only verified change evidence opens in the sidebar');
  await resultsPage.setViewportSize({ width: 1440, height: 900 });
  await sidebarAction.click();
  const reviewPanel = resultsPage.getByRole('region', { name: '文件变更', exact: true });
  await reviewPanel.getByText('+after', { exact: true }).waitFor();
  const resultGrip = resultsPage.getByRole('separator', { name: '调整结果审阅宽度' });
  const historyGrip = resultsPage.getByRole('separator', { name: '调整对话历史宽度' });
  await resultGrip.waitFor();
  const initial = await reviewPanel.boundingBox();
  const box = await resultGrip.boundingBox();
  await resultsPage.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await resultsPage.mouse.down();
  await resultsPage.mouse.move(box.x + box.width / 2 + 58, box.y + box.height / 2, { steps: 6 });
  await resultsPage.mouse.up();
  assert.ok((await reviewPanel.boundingBox()).width < initial.width - 50);
  const historyBefore = await historyGrip.getAttribute('aria-valuenow');
  await historyGrip.press('ArrowRight');
  assert.equal(Number(await historyGrip.getAttribute('aria-valuenow')), Number(historyBefore) + 12);
  const fileGrip = reviewPanel.getByRole('separator', { name: '调整变更文件列表宽度' });
  await fileGrip.waitFor();
  const listWidth = Number(await fileGrip.getAttribute('aria-valuenow'));
  await fileGrip.press('ArrowLeft');
  assert.equal(Number(await fileGrip.getAttribute('aria-valuenow')), listWidth + 12);
  await reviewPanel.getByRole('navigation', { name: '变更文件', exact: true }).getByRole('button').nth(1).click();
  await reviewPanel.getByText('-old config', { exact: true }).waitFor();
  assert.equal(await reviewPanel.getByRole('button', { name: /在文件夹中查看/ }).count(), 0);
  assert.equal(await resultsInput.inputValue(), '检查结果展开时继续输入');
  await resultsPage.screenshot({ path: resolve(evidence, 'conversation-result-split-light.png') });
  const openWorkspace = resultsPage.getByRole('button', { name: '打开右侧栏', exact: true });
  const browserAddress = resultsPage.getByRole('textbox', { name: '网页地址', exact: true });
  const openTool = async name => {
    await resultsPage.getByRole('button', { name: '新建标签页', exact: true }).click();
    await resultsPage.getByRole('menuitem', { name, exact: true }).click();
  };
  await openTool('浏览器');
  await browserAddress.fill(previewHost + '/projects');
  await browserAddress.press('Enter');
  const previewFrame = resultsPage.frameLocator('iframe[title="本地网页预览"]');
  await previewFrame.getByRole('heading', { name: '项目列表' }).waitFor();
  await browserAddress.fill(previewHost + '/project');
  await browserAddress.press('Enter');
  await previewFrame.getByRole('heading', { name: '项目详情' }).waitFor();
  await resultsPage.getByRole('button', { name: '后退', exact: true }).click();
  await previewFrame.getByRole('heading', { name: '项目列表' }).waitFor();
  await resultsPage.getByRole('button', { name: '前进', exact: true }).click();
  await previewFrame.getByRole('heading', { name: '项目详情' }).waitFor();
  const beforeRefresh = previewRequests;
  await resultsPage.getByRole('button', { name: '刷新网页', exact: true }).click();
  await previewFrame.getByRole('heading', { name: '项目详情' }).waitFor();
  assert.ok(previewRequests > beforeRefresh, 'refresh reloads the actual local service');
  await openTool('浏览器');
  await browserAddress.fill('file:///C:/private.txt');
  await browserAddress.press('Enter');
  await resultsPage.getByText('请输入 HTTP 或 HTTPS 地址。').waitFor();
  assert.equal(await resultsPage.locator('iframe[title="本地网页预览"]').count(), 0);
  await resultsPage.getByRole('button', { name: '关闭标签页 浏览器', exact: true }).click();
  await previewFrame.getByRole('heading', { name: '项目详情' }).waitFor();
  await resultsPage.screenshot({ path: resolve(evidence, 'conversation-workspace-browser.png') });
  await openTool('文件');
  await resultsPage.getByRole('button', { name: 'README.md', exact: true }).click();
  await resultsPage.getByRole('tab', { name: 'README.md', exact: true }).waitFor();
  await resultsPage.getByText(/发布前运行构建验证/).waitFor();
  await resultsPage.getByRole('button', { name: '关闭标签页 README.md' }).click();
  assert.equal(await resultsPage.getByRole('tab', { name: 'README.md' }).count(), 0);
  await openTool('终端');
  await resultsPage.getByRole('button', { name: '启动本地终端', exact: true }).click();
  const terminalInput = resultsPage.getByRole('textbox', { name: '本地终端输入' });
  await terminalInput.waitFor();
  await resultsPage.keyboard.type('echo RUN');
  await resultsPage.keyboard.press('Enter');
  await resultsPage.getByText('终端已退出（7）', { exact: true }).waitFor();
  await resultsPage.screenshot({ path: resolve(evidence, 'conversation-workspace-terminal.png') });
  await resultsPage.getByRole('button', { name: '扩大右侧栏' }).click();
  await resultsPage.getByRole('dialog', { name: '对话工作区' }).waitFor();
  assert.equal(await resultGrip.isVisible(), false);
  await resultsPage.getByRole('button', { name: '退出大视图' }).click();
  await resultGrip.waitFor();
  await resultsPage.getByRole('button', { name: '收起右侧栏' }).click();
  assert.equal(await openWorkspace.getAttribute('aria-expanded'), 'false');
  await openWorkspace.click();
  await resultsPage.getByRole('tab', { name: '终端', exact: true, selected: true }).waitFor();
  await resultsPage.getByRole('button', { name: '关闭标签页 终端', exact: true }).click();
  await resultsPage.waitForFunction(() => Boolean(sessionStorage.getItem('fixture-terminal-closed')));
  await resultsPage.getByRole('tab', { name: previewHost, exact: true }).click();
  await previewFrame.getByRole('heading', { name: '项目详情' }).waitFor();
  await resultsPage.getByRole('tab', { name: '变更', exact: true }).click();
  await reviewPanel.getByText('-old config', { exact: true }).waitFor();
  assert.equal(await resultsInput.inputValue(), '检查结果展开时继续输入');
  await resultsPage.emulateMedia({ colorScheme: 'dark' });
  await resultsPage.screenshot({ path: resolve(evidence, 'conversation-result-split-dark.png') });
  await resultsPage.setViewportSize({ width: 390, height: 680 });
  await resultsPage.getByRole('dialog', { name: '文件变更', exact: true }).waitFor();
  assert.equal(await fileGrip.isVisible(), false);
  assert.equal(await reviewPanel.getByRole('combobox', { name: '选择变更文件', exact: true }).inputValue(), '1');
  await reviewPanel.getByText('-old config', { exact: true }).waitFor();
  await resultsPage.screenshot({ path: resolve(evidence, 'conversation-result-drawer-dark.png') });
  await resultsPage.keyboard.press('Escape');
  await reviewPanel.waitFor({ state: 'detached' });
  await resultsPage.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '打开右侧栏');
  assert.equal(await resultsInput.inputValue(), '检查结果展开时继续输入');
  await resultsPage.goto(url + '?result-sidebar');
  await resultsPage.getByRole('button', { name: '构建报告', exact: true }).click();
  const artifactDialog = resultsPage.getByRole('dialog', { name: '工作流产物', exact: true });
  await artifactDialog.getByRole('img', { name: 'PDF 第 1 页' }).waitFor();
  await artifactDialog.getByRole('button', { name: '下一页' }).click();
  const secondPage = artifactDialog.getByRole('img', { name: 'PDF 第 2 页' });
  await secondPage.waitFor();
  const pixel = await secondPage.evaluate(canvas => [...canvas.getContext('2d').getImageData(canvas.width / 2, canvas.height / 2, 1, 1).data]);
  assert.ok(pixel[1] > pixel[0] && pixel[1] > pixel[2], 'the second PDF page rendered its distinct content');
  await resultsPage.screenshot({ path: resolve(evidence, 'conversation-artifact-pdf.png') });
  const artifactPicker = artifactDialog.getByRole('combobox', { name: '会话结果' });
  await artifactPicker.selectOption('10');
  await artifactDialog.getByRole('heading', { name: '发布说明' }).waitFor();
  await artifactPicker.selectOption('11');
  await artifactDialog.getByLabel('产物内容').getByText('const buildPassed = true;', { exact: true }).waitFor();
  await artifactPicker.selectOption('12');
  const artifactImage = artifactDialog.getByRole('img', { name: '构建截图' });
  await artifactImage.waitFor();
  assert.equal(await artifactImage.evaluate(image => image.decode().then(() => image.naturalWidth)), 1);
  const artifactLink = artifactDialog.getByRole('button', { name: '构建截图', exact: true });
  await artifactLink.press('Shift+F10');
  const sourceRun = artifactDialog.getByRole('menuitem', { name: '查看来源运行', exact: true });
  await sourceRun.waitFor();
  await sourceRun.press('Escape');
  assert.equal(await artifactLink.evaluate(node => node === document.activeElement), true);
  await artifactLink.click();
  await sourceRun.click();
  await resultsPage.waitForFunction(() => sessionStorage.getItem('fixture-opened-result-run') === 'run-fixture');
  await resultsPage.close();

  const workbench = await browser.newPage({ viewport: { width: 1024, height: 768 } });
  workbench.on('pageerror', error => errors.push(error.message));
  await workbench.goto(url + '?shell-entry&workspace-preview');
  const release = workbench.getByRole('button', { name: /^发布前检查/ }).first();
  const followup = workbench.getByRole('button', { name: /^优化项目筛选体验/ }).first();
  await release.waitFor();
  await workbench.getByRole('button', { name: '查看变更', exact: true }).click();
  await workbench.getByRole('separator', { name: '调整结果审阅宽度' }).waitFor();
  await workbench.locator('#shell-sidebar').waitFor({state:'hidden'});
  assert.equal(await workbench.getByRole('dialog', { name: '文件变更', exact: true }).count(), 0);
  await workbench.getByRole('button', { name: '新建标签页', exact: true }).click();
  await workbench.getByRole('menuitem', { name: '浏览器', exact: true }).click();
  const activeBrowserTab = workbench.getByRole('tab', { name: '浏览器', exact: true, selected: true });
  const sidebarToggle = workbench.locator('button[aria-controls="shell-sidebar"]');
  await sidebarToggle.click();
  await workbench.locator('#shell-sidebar').waitFor();
  await followup.click();
  await activeBrowserTab.waitFor({ state: 'detached' });
  if (!await release.isVisible()) await sidebarToggle.click();
  await release.click();
  await activeBrowserTab.waitFor();
  await showSessionDetails(workbench);
  const settingsDrawer = workbench.getByRole('dialog', { name: '会话详情', exact: true });
  await settingsDrawer.getByRole('button', { name: '关闭会话详情', exact: true }).click();
  await activeBrowserTab.waitFor();
  await workbench.close();

  const composer = await browser.newPage({ viewport: { width: 1376, height: 862 } });
  composer.on('pageerror', error => errors.push(error.message));
  await composer.goto(`${url}?workspace-entry=1`);
  await composer.getByRole('button', { name: '打开对话', exact: true }).click();
  await selectExecutor(composer, 'personal.claude');
  await prepareConversation(composer);
  await composer.getByRole('log', { name: '对话消息' }).waitFor();
  const defaultChat = await readingArea(composer);
  assert.equal(await composer.locator('.workspace-registry-project-layout').count(), 0, 'chat is a main surface rather than a project detail');
  assert.ok(defaultChat.log.height >= 400 && defaultChat.log.width >= 720, 'the desktop reading area has useful space');
  assert.equal(defaultChat.main.paddingLeft, '0px');
  await composer.getByRole('button', { name: '对话列表', exact: true }).click();
  const focusedChat = await readingArea(composer);
  assert.ok(focusedChat.log.width > defaultChat.log.width + 180 && focusedChat.log.height === defaultChat.log.height,
    `collapsing the list returns space to the transcript: ${JSON.stringify({ expanded: defaultChat.log, collapsed: focusedChat.log })}`);
  await composer.screenshot({ path: resolve(evidence, 'full-workspace-conversation.png') });
  const archive = await sessionAction(composer, '归档');
  await archive.waitFor();
  await composer.keyboard.press('Escape');
  await archive.waitFor({ state: 'hidden' });
  await waitForSessionFocus(composer);
  await composer.getByRole('button', { name: '对话列表', exact: true }).click();
  const defaultInput = composer.getByRole('textbox', { name: '消息', exact: true });
  await defaultInput.fill('往返工作区仍保留的草稿');
  await composer.getByLabel('项目操作', { exact: true }).click();
  await composer.getByRole('button', { name: '管理项目', exact: true }).click();
  await composer.getByRole('button', { name: '打开对话', exact: true }).waitFor();
  await composer.getByRole('button', { name: '打开对话', exact: true }).click();
  assert.equal(await defaultInput.inputValue(), '往返工作区仍保留的草稿');
  await composer.setViewportSize({ width: 1013, height: 675 });
  if (await composer.getByRole('button', { name: '对话列表', exact: true }).getAttribute('aria-expanded') === 'true') await composer.getByRole('button', { name: '对话列表', exact: true }).click();
  await composer.waitForFunction(() => document.querySelector('.workspace-conversations-body')?.classList.contains('is-single-pane'));
  const minimumChat = await readingArea(composer);
  for (const layout of [defaultChat, focusedChat, minimumChat]) {
    assert.ok(Math.abs(layout.transcript.left - layout.card.left) <= 1 && Math.abs(layout.transcript.right - layout.card.right) <= 1);
  }
  writeFileSync(resolve(evidence, 'reading-area.json'), JSON.stringify({ defaultChat, focusedChat, minimumChat }, null, 2));
  await composer.screenshot({ path: resolve(evidence, 'minimum-default-conversation.png') });
  assert.ok(minimumChat.log.width > 800 && minimumChat.log.height >= 280 && !minimumChat.overflow, 'the minimum window gives the transcript the full content width');
  await composer.setViewportSize({ width: 768, height: 675 });
  await composer.getByRole('button', { name: '对话列表', exact: true }).click();
  await composer.getByRole('separator', { name: '调整对话历史宽度' }).waitFor();
  assert.equal(await defaultInput.isVisible(), true, 'docked history keeps the composer available');
  await composer.setViewportSize({ width: 680, height: 675 });
  await composer.locator('.workspace-conversations-body.is-single-pane').waitFor();
  await composer.getByRole('button', { name: '对话列表', exact: true }).click();
  assert.ok(await composer.locator('.workspace-conversation textarea').evaluate(input => Boolean(input.closest('[inert]'))), 'history overlay pauses chat editing');
  await composer.locator('.workspace-conversations-list button').filter({ hasText: '新对话' }).last().click();
  assert.equal(await defaultInput.inputValue(), '往返工作区仍保留的草稿');
  await composer.setViewportSize({ width: 1376, height: 862 });
  await (await attachmentButton(composer, '选择可修改文件')).click();
  await composer.getByText('允许读取及修改：tests/合成文件.txt', { exact: true }).waitFor();
  const composerInput = composer.getByRole('textbox', { name: '消息', exact: true });
  const composerSend = composer.getByRole('button', { name: '发送', exact: true });
  await composerInput.fill('短窗口下的合成投递');
  const desktopComposer = await composerBounds(composerSend);
  await composerInput.fill(Array.from({ length: 18 }, (_, index) => '草稿第 ' + (index + 1) + ' 行').join('\n'));
  const grownComposer = await composerBounds(composerSend);
  assert.ok(grownComposer.inside && grownComposer.hit && grownComposer.input.clientHeight > desktopComposer.input.clientHeight, 'a multiline draft grows without hiding the send action');
  assert.ok(grownComposer.input.scrollHeight > grownComposer.input.clientHeight, 'very long drafts scroll within the bounded input');
  await composerInput.fill('短窗口下的合成投递');
  await showSessionDetails(composer);
  await composer.getByRole('region', { name: '会话详情' }).waitFor();
  await composer.setViewportSize({ width: 1013, height: 675 });
  await waitForSettingsLayout(composer);
  const settingsAtMinimum = composer.getByRole('dialog', { name: '会话详情', exact: true });
  if (await settingsAtMinimum.isVisible()) {
    assert.equal(await composerInput.inputValue(), '短窗口下的合成投递');
    await composer.keyboard.press('Escape');
    await settingsAtMinimum.waitFor({ state: 'hidden' });
  }
  const minimumBefore = await composerBounds(composerSend);
  await composerInput.focus();
  await composerInput.press('Tab');
  const composerConfig = permissionTrigger(composer);
  assert.ok(await composerConfig.evaluate(element => element === document.activeElement), 'the toolbar remains keyboard accessible in the minimum window');
  await composerConfig.press('Tab');
  const minimumAfter = await composerBounds(composerSend);
  const sendFocused = await composerSend.evaluate(el => el === document.activeElement);
  await composer.screenshot({ path: resolve(evidence, 'minimum-workspace-composer.png') });
  const narrow = await browser.newPage({ viewport: { width: 320, height: 640 } });
  narrow.on('pageerror', error => errors.push(error.message));
  await narrow.goto(url);
  await selectExecutor(narrow, 'personal.codex');
  await prepareConversation(narrow);
  await (await attachmentButton(narrow, '选择图片')).click();
  const narrowInput = narrow.getByRole('textbox', { name: '消息', exact: true });
  await narrowInput.fill('窄窗口');
  await narrowInput.press('Tab');
  const narrowComposer = await composerBounds(narrow.getByRole('button', { name: '发送', exact: true }));
  const composerGeometry = { desktopComposer, minimumBefore, minimumAfter, narrowComposer };
  writeFileSync(resolve(evidence, 'composer-geometry.json'), JSON.stringify({ ...composerGeometry, defaultChat, focusedChat, minimumChat }, null, 2));
  assert.ok(desktopComposer.inside && desktopComposer.hit, 'the workspace composer fits at the desktop default');
  assert.ok(minimumBefore.inside && minimumBefore.hit, 'the minimum workspace window keeps send visible even with settings open');
  assert.ok(minimumAfter.inside && minimumAfter.hit && sendFocused, 'the minimum window exposes the focused send action');
  assert.ok(Math.abs(minimumAfter.panel.top - minimumBefore.panel.top) <= 1, 'focusing the send action must not scroll the workspace shell');
  assert.ok(narrowComposer.inside && narrowComposer.hit, 'the 320px composer keeps the send action inside the pane');
  await composerSend.click();
  await composer.getByText('短窗口下的合成投递', { exact: true }).waitFor();
  await composer.close();
  await narrow.close();

  const accessContext = await browser.newContext({ viewport: { width: 1013, height: 675 } });
  const accessPage = await accessContext.newPage();
  accessPage.on('pageerror', error => errors.push(error.message));
  await accessPage.goto(url);
  await selectExecutor(accessPage, 'personal.codex');
  await permissionTrigger(accessPage).click();
  assert.equal(await permissionMenu(accessPage).locator('[aria-pressed="true"]').getAttribute('data-permission'), 'text_suggestions');
  await permissionMenu(accessPage).getByText(/Windows 兼容沙箱隔离较少/).waitFor();
  assert.equal(await accessPage.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  await accessPage.screenshot({ path: resolve(evidence, 'codex-access-create-compact.png') });
  await selectPermission(accessPage, 'workspace_tools_unelevated');
  await prepareConversation(accessPage);
  const accessInput = accessPage.getByRole('textbox', { name: '消息', exact: true });
  await permissionTrigger(accessPage).and(accessPage.locator('[aria-description="Windows 兼容沙箱"]')).waitFor();
  assert.equal(await accessPage.getByText(/此会话提供文字建议/).count(), 0);
  await accessInput.fill('权限选择后保留中文草稿');
  assert.equal(await accessPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')).execution_access), 'workspace_tools_unelevated');
  await showSessionDetails(accessPage);
  await accessPage.getByRole('region', { name: '会话详情', exact: true }).getByText('工作区执行 · Windows 兼容沙箱', { exact: true }).waitFor();
  const accessPanel = accessPage.getByRole('region', { name: '会话详情', exact: true });
  await accessPanel.getByText('详细能力', { exact: true }).click();
  assert.match(await accessPanel.innerText(), /可读取和修改工作区、执行原生命令/);
  assert.match(await accessPanel.innerText(), /隔离较少/);
  const accessDrawer = accessPage.getByRole('dialog', { name: '会话详情', exact: true });
  if (await accessDrawer.isVisible()) {
    await accessPage.keyboard.press('Escape');
    await accessDrawer.waitFor({ state: 'hidden' });
    assert.equal(await accessInput.inputValue(), '权限选择后保留中文草稿');
  }
  const accessGeometry = await composerBounds(accessPage.getByRole('button', { name: '发送', exact: true }));
  assert.ok(accessGeometry.inside && accessGeometry.hit, 'tool permission details keep the compact composer operable');
  await accessPage.reload();
  assert.equal(await accessInput.inputValue(), '权限选择后保留中文草稿');
  await permissionTrigger(accessPage).and(accessPage.locator('[aria-description="Windows 兼容沙箱"]')).waitFor();
  await showSessionDetails(accessPage);
  await accessPage.getByRole('region', { name: '会话详情', exact: true }).getByText('工作区执行 · Windows 兼容沙箱', { exact: true }).waitFor();
  await accessPage.keyboard.press('Escape');
  await prepareConversation(accessPage);
  await accessPage.waitForFunction(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).sessions.length === 2);
  assert.equal(await accessPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')).runtime_provider), 'personal.codex');
  assert.equal(await accessPage.evaluate(() => Object.hasOwn(JSON.parse(sessionStorage.getItem('fixture-last-create-input')), 'execution_access')), false, 'a previous session grant never becomes a creation default');
  await accessContext.close();

  const nativePermissions = [
    { value: 'read_only', label: '只读分析 · 原生', scope: '使用 Codex 原生只读沙箱；本地文件不可写入。' },
    { value: 'workspace_write', label: '工作区开发 · 原生', scope: '使用 Codex 原生工作区写入沙箱，可读写当前工作区并执行允许的命令。' },
    { value: 'full_access', label: '完全访问 · 原生', scope: '使用 Codex 原生完全访问；工作目录不是文件系统沙箱，不授予操作系统管理员权限。' },
  ].map(permission => ({ ...permission, provider: 'personal.codex' })).concat([
    { provider: 'personal.claude', value: 'read_only', label: '只读分析 · 原生', scope: '仅开放原生 Read、Glob、Grep；读取遵循原生规则，工作目录非沙箱。' },
    { provider: 'personal.claude', value: 'full_access', label: '完全访问 · 原生', scope: 'Claude Code 原生完全访问；工作目录非沙箱，不授予管理员权限。' },
    { provider: 'acp.deepseek-harness', value: 'read_only', label: '只读分析 · 原生', scope: '使用 Harness 原生只读策略；不可修改文件或执行命令。' },
    { provider: 'acp.deepseek-harness', value: 'workspace_write', label: '工作区开发 · 原生', scope: '使用 Harness 原生工作区写入沙箱，可读写当前工作区并执行允许的命令。' },
    { provider: 'acp.deepseek-harness', value: 'full_access', label: '完全访问 · 原生', scope: 'Harness 原生完全访问；工作目录非沙箱，不授予管理员权限。' },
    { provider: 'acp.opencode', value: 'read_only', label: '只读分析 · 原生', scope: '使用 OpenCode 原生只读策略；仅开放读取，其他工具被拒绝。' },
    { provider: 'acp.opencode', value: 'full_access', label: '完全访问 · 原生', scope: 'OpenCode 原生完全访问；工作目录非沙箱，不授予管理员权限。' },
  ]);
  for (const permission of nativePermissions) {
    const claude = permission.provider === 'personal.claude';
    const harness = permission.provider === 'acp.deepseek-harness';
    const opencode = permission.provider === 'acp.opencode';
    const context = await browser.newContext({ viewport: { width: 1024, height: 768 }, reducedMotion: 'reduce' });
    const nativePage = await context.newPage();
    nativePage.on('pageerror', error => errors.push(error.message));
    try {
      await nativePage.goto(url);
      await selectExecutor(nativePage, permission.provider);
      await permissionTrigger(nativePage).press('Enter');
      const menu = permissionMenu(nativePage);
      assert.equal(await menu.locator('[aria-pressed="true"]').getAttribute('data-permission'), claude ? 'selected_workspace_files' : harness || opencode ? 'read_only' : 'text_suggestions');
      assert.deepEqual(await menu.locator('[data-permission]').evaluateAll(options => options.map(option => option.dataset.permission)),
        claude ? ['selected_workspace_files', 'read_only', 'full_access']
          : harness ? ['read_only', 'workspace_write', 'full_access']
          : opencode ? ['read_only', 'full_access']
          : ['text_suggestions', 'read_only', 'workspace_write', 'full_access', 'workspace_tools', 'workspace_tools_unelevated']);
      await menu.getByText(permission.scope, { exact: true }).waitFor();
      await menu.getByText('新对话创建时生效', { exact: true }).waitFor();
      assert.doesNotMatch(await menu.locator(`[data-permission="${permission.value}"]`).innerText(), /禁止联网或提权/);
      await permissionTrigger(nativePage).press('Home');
      await nativePage.keyboard.press('ArrowDown');
      assert.equal(await nativePage.evaluate(() => document.activeElement?.dataset.permission), harness ? 'workspace_write' : opencode ? 'full_access' : 'read_only');
      await selectPermission(nativePage, permission.value);
      await prepareConversation(nativePage);
      await permissionTrigger(nativePage).waitFor();
      const draft = nativePage.getByRole('textbox', { name: '消息', exact: true });
      await draft.fill(permission.label + '的独立草稿');
      const created = await nativePage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
      assert.equal(created.execution_access, permission.value);
      assert.equal(created.runtime_provider, permission.provider);
      if (claude) assert.equal(await nativePage.locator('.workspace-conversation-attachments').count(), 0, 'native Claude has no legacy one-turn attachment grant');
      const originalId = await nativePage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).sessions[0].session_id);
      await showSessionDetails(nativePage);
      const pane = nativePage.getByRole('region', { name: '会话详情', exact: true });
      await pane.getByText(permission.label, { exact: true }).waitFor();
      await pane.getByText(permission.scope, { exact: true }).waitFor();
      assert.equal(await pane.getByRole('combobox').count(), 0, 'bound sessions expose no live permission mutation');
      assert.equal(await pane.locator('details').filter({ has: nativePage.getByText('详细能力', { exact: true }) }).getAttribute('open'), null, 'capability explanations start collapsed');
      await pane.getByText('详细能力', { exact: true }).click();
      for (const boundary of harness ? [
        '工具权限在新建对话时确定，已有对话不会自动升级。',
        permission.value === 'read_only' ? '未开放文件写入和命令工具。' : '使用官方原生文件和命令工具，遵循当前权限与平台配置。',
        'HiMind 会取消 Harness 的权限请求。此处无法回应协作提问。',
      ] : opencode ? [
        '工具权限在新建对话时确定，已有对话不会自动升级。',
        permission.value === 'read_only' ? '未开放文件写入和命令工具。' : '沿用原生工具、MCP 和插件配置，网络遵循执行器配置。',
        '此执行器未提供工作区写入沙箱。',
        '仅处理本轮会话权限请求，不处理协作提问。',
      ] : claude ? [
        '工具权限在新建对话时确定，已有对话不会自动升级。',
        permission.value === 'full_access'
          ? '沿用原生工具、MCP、Skills 和 hooks 配置，HiMind 不强制开启。'
          : '未开放写入、命令、MCP、Skills 或 hooks。文件读取仍遵循原生规则。',
        '此处无法处理原生工具审批或协作提问。',
      ] : [
        '工具权限在新建对话时确定，已有对话不会自动升级。',
        '原生工具、MCP 和插件继承用户与项目配置，HiMind 不强制开启。',
        '本地沙箱不约束 MCP、插件等外部工具的全部副作用。',
        '网络遵循原生配置；不保证与 Codex 命令行的默认行为相同。',
        '原生审批请求会被拒绝。此处无法回应协作提问。',
      ]) await pane.getByText(boundary, { exact: true }).waitFor();
      if (!harness && !opencode && (!claude || permission.value === 'full_access')) assert.match(await pane.innerText(), /已启动的命令可能在本轮停止后继续运行/);
      else assert.doesNotMatch(await pane.innerText(), /已启动的命令可能在本轮停止后继续运行/);
      await nativePage.reload();
      await draft.waitFor();
      assert.equal(await draft.inputValue(), permission.label + '的独立草稿');
      await showSessionDetails(nativePage);
      await pane.getByText(permission.label, { exact: true }).waitFor();
      await pane.getByText(permission.scope, { exact: true }).waitFor();
      assert.equal(await nativePage.evaluate(id => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).executionAccess[id], originalId), permission.value);
      for (const theme of ['light', 'dark']) {
        await nativePage.emulateMedia({ colorScheme: theme });
        for (const [width, height] of [[320, 680], [360, 768], [768, 800], [1024, 768], [1440, 900]]) {
          await nativePage.setViewportSize({ width, height });
          await waitForSettingsLayout(nativePage);
          await pane.getByText(permission.label, { exact: true }).waitFor();
          const bounds = await pane.evaluate(element => {
            const read = node => {
              const { left, right, top, bottom, width, height } = node.getBoundingClientRect();
              const style = getComputedStyle(node);
              return { left, right, top, bottom, width, height, paddingLeft: parseFloat(style.paddingLeft), paddingRight: parseFloat(style.paddingRight),
                clientWidth: node.clientWidth, scrollWidth: node.scrollWidth, color: style.color, background: style.backgroundColor };
            };
            const color = value => value.match(/[\d.]+/g).slice(0, 3).map(Number).map(channel => {
              const linear = channel / 255;
              return linear <= .04045 ? linear / 12.92 : ((linear + .055) / 1.055) ** 2.4;
            }).reduce((sum, channel, index) => sum + channel * [.2126, .7152, .0722][index], 0);
            const contrast = (a, b) => (Math.max(color(a), color(b)) + .05) / (Math.min(color(a), color(b)) + .05);
            const panel = read(element);
            const heading = read(element.querySelector('header'));
            const body = read(element.querySelector('.workspace-conversation-settings-body'));
            const facts = read(element.querySelector('dl'));
            const close = element.querySelector('[aria-label="关闭会话详情"]');
            const closeBox = read(close);
            return { viewport: [innerWidth, innerHeight], panel, heading, body, facts, close: closeBox, drawer: Boolean(element.closest('dialog:modal')),
              closeHit: close.contains(document.elementFromPoint((closeBox.left + closeBox.right) / 2, (closeBox.top + closeBox.bottom) / 2)),
              leftDelta: Math.abs(heading.left + heading.paddingLeft - body.left - body.paddingLeft),
              rightDelta: Math.abs(heading.right - heading.paddingRight - body.right + body.paddingRight),
              textContrast: contrast(panel.color, panel.background),
              secondaryContrast: contrast(getComputedStyle(element.querySelector('dt')).color, panel.background),
              overflow: document.documentElement.scrollWidth > innerWidth };
          });
          const composer = await composerBounds(nativePage.getByRole('button', { name: '发送', exact: true }));
          assert.ok(!bounds.overflow && bounds.panel.left >= 0 && bounds.panel.right <= width + 1
            && bounds.panel.top >= 0 && bounds.panel.bottom <= height + 1, permission.value + ' settings fit ' + width + ' ' + theme + ' ' + JSON.stringify(bounds));
          assert.ok(bounds.leftDelta <= 1 && bounds.rightDelta <= 1 && bounds.body.paddingLeft === 16 && bounds.body.paddingRight === 16,
            'settings heading and content retain the v0.3 16px baseline');
          assert.ok(bounds.panel.scrollWidth <= bounds.panel.clientWidth + 1 && bounds.closeHit && composer.inside && composer.hit !== bounds.drawer,
            `${permission.provider}/${permission.value}/${theme}/${width}: settings preserve the composer and only the drawer shields it ${JSON.stringify({ bounds, composer })}`);
          assert.ok(bounds.textContrast >= 4.5 && bounds.secondaryContrast >= 4.5, 'native permission summary retains readable theme contrast');
          const screenshot = resolve(evidence, `native-access-${claude ? 'claude-' : harness ? 'harness-' : opencode ? 'opencode-' : ''}${permission.value}-${theme}-${width}.png`);
          await nativePage.screenshot({ path: screenshot });
          nativeAccessGeometry.push({ provider: permission.provider, permission: permission.value, theme, width, height, ...bounds, composer, screenshot });
        }
      }
      await nativePage.keyboard.press('Escape');
      await pane.waitFor({ state: 'detached' });
      await waitForSessionFocus(nativePage);
      await prepareConversation(nativePage);
      await nativePage.waitForFunction(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).sessions.length === 2);
      assert.equal(await nativePage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')).execution_access), harness || opencode ? 'read_only' : undefined,
        'native permission resets to the safe next creation default');
      const restored = await nativePage.evaluate(id => {
        const backend = JSON.parse(localStorage.getItem('managed-conversation-browser-backend'));
        return { access: backend.executionAccess[id], events: backend.events.length };
      }, originalId);
      assert.deepEqual(restored, { access: permission.value, events: 0 }, 'settings and new creation cannot mutate the original binding or send model requests');
      nativeAccessCases.push({ provider: permission.provider, permission: permission.value, created: created.execution_access, restored: restored.access,
        default: claude ? 'selected_workspace_files' : harness || opencode ? 'read_only' : 'text_suggestions', source: 'isolated browser backend fixture; no native executor invoked' });
      if (claude) {
        await showSessionDetails(nativePage);
        await nativePage.getByRole('region', { name: '会话详情', exact: true }).getByText('本轮可授权指定文件', { exact: true }).waitFor();
        await nativePage.keyboard.press('Escape');
        await nativePage.locator('.conversation-session-link').nth(1).click();
        await nativePage.getByRole('textbox', { name: '消息', exact: true }).fill('合成停止权限边界');
        await nativePage.getByRole('button', { name: '发送', exact: true }).click();
        const stop = nativePage.getByRole('button', { name: '停止本轮', exact: true });
        await stop.waitFor();
        assert.equal(await stop.getAttribute('title'), permission.value === 'full_access' ? '停止本轮生成；已启动命令可能继续运行' : '停止当前轮次');
        await stop.click();
        await nativePage.getByText(permission.value === 'full_access' ? '本轮生成已停止；已启动的命令可能继续运行。' : '本轮已停止', { exact: true }).waitFor();
      }
    } finally { await context.close(); }
  }
  writeFileSync(resolve(evidence, 'native-access-fixture.json'), JSON.stringify({ kind: 'browser-fixture-only', cases: nativeAccessCases, geometry: nativeAccessGeometry }, null, 2));

  for (const provider of ['personal.codex', 'personal.claude', 'acp.deepseek-harness', 'acp.opencode']) {
    const context = await browser.newContext({ viewport: { width: 1024, height: 768 }, reducedMotion: 'reduce' });
    const creationPage = await context.newPage();
    creationPage.on('pageerror', error => errors.push(error.message));
    try {
      await creationPage.goto(url);
      await selectExecutor(creationPage, provider);
      await selectPermission(creationPage, 'read_only');
      await prepareConversation(creationPage);
      await permissionTrigger(creationPage).waitFor();
      const draft = creationPage.getByRole('textbox', { name: '消息', exact: true });
      await draft.fill('保留原会话的独立草稿');
      const originalId = await creationPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).sessions[0].session_id);
      const createToggle = permissionTrigger(creationPage);
      const boundPane = creationPage.getByRole('region', { name: '会话详情', exact: true });
      const createPane = permissionMenu(creationPage);
      await showSessionDetails(creationPage);
      await boundPane.getByText('只读分析 · 原生', { exact: true }).waitFor();
      assert.equal(await executorTrigger(creationPage).count(), 0);
      await creationPage.keyboard.press('Escape');
      await waitForSessionFocus(creationPage);
      await creationPage.getByRole('button', { name: '新建对话', exact: true }).click();
      await boundPane.waitFor({ state: 'detached' });
      await draft.fill('第二条会话的草稿');
      await createToggle.click();
      await createPane.getByText('新对话创建时生效', { exact: true }).waitFor();
      await selectPermission(creationPage, 'full_access');
      await createToggle.press('Enter');
      await createToggle.press('Escape');
      await createPane.waitFor({ state: 'hidden' });
      assert.equal(await createToggle.evaluate(element => document.activeElement === element), true, 'creation Escape restores its own trigger');
      await createToggle.click();
      for (const theme of ['light', 'dark']) {
        await creationPage.emulateMedia({ colorScheme: theme });
        for (const width of [320, 360, 1024]) {
          const height = width < 400 ? 680 : 768;
          await creationPage.setViewportSize({ width, height });
          await createPane.waitFor();
          await creationPage.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
          const bounds = await creationPage.locator('.conversation-toolbar-menu.is-permission[open]').evaluate(root => {
            const rect = el => {
              const { left, right, top, bottom, width, height } = el.getBoundingClientRect();
              return { left, right, top, bottom, width, height };
            };
            const element = root.querySelector('.conversation-toolbar-options');
            const trigger = root.querySelector('summary');
            const box = trigger.getBoundingClientRect();
            const panel = rect(element);
            return { panel, trigger: rect(trigger), panelHit: element.contains(document.elementFromPoint(panel.left + panel.width / 2, panel.top + 20)), horizontalOverflow: document.documentElement.scrollWidth > innerWidth || element.scrollWidth > element.clientWidth,
              triggerHit: trigger.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)),
              menus: [...document.querySelectorAll('.conversation-toolbar-menu.is-permission')].map(menu => ({
                open: menu.open,
                rect: rect(menu),
                summary: rect(menu.querySelector('summary')),
                options: rect(menu.querySelector('.conversation-toolbar-options')),
                optionsStyle: (() => { const style = getComputedStyle(menu.querySelector('.conversation-toolbar-options')); return { position: style.position, width: style.width, insetInlineStart: style.insetInlineStart, display: style.display, transform: style.transform }; })(),
                ancestors: [menu.parentElement, menu.parentElement?.parentElement, menu.parentElement?.parentElement?.parentElement].map(item => item ? { tag: item.tagName, className: String(item.className), rect: rect(item), display: getComputedStyle(item).display, visibility: getComputedStyle(item).visibility } : null),
              })) };
          });
          const composer = await composerBounds(creationPage.getByRole('button', { name: '发送', exact: true }));
          const reachesControls = bounds.panelHit && bounds.triggerHit && composer.hit;
          if (bounds.horizontalOverflow || !reachesControls || !composer.inside) {
            writeFileSync(resolve(evidence, 'existing-create-failure.json'), JSON.stringify({ provider, theme, width, height, ...bounds, composer }, null, 2));
            await creationPage.screenshot({ path: resolve(evidence, 'existing-create-failure.png') });
          }
          assert.ok(bounds.panel.width >= 190 && bounds.panel.left >= 0 && bounds.panel.right <= width + 1 && bounds.panel.top >= 0 && bounds.panel.bottom <= height + 1,
            'creation settings fit in the new draft');
          assert.ok(!bounds.horizontalOverflow && reachesControls && composer.inside,
            'the permission menu and composer stay usable at all tested widths');
          assert.equal(await draft.inputValue(), '第二条会话的草稿');
          const screenshot = resolve(evidence, `existing-create-${provider.split('.')[1]}-${theme}-${width}.png`);
          await creationPage.screenshot({ path: screenshot });
          existingCreationGeometry.push({ provider, theme, width, height, ...bounds, composer, screenshot });
        }
      }
      await prepareConversation(creationPage);
      await permissionTrigger(creationPage).waitFor();
      await creationPage.waitForFunction(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).sessions.length === 2);
      const created = await creationPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
      assert.equal(created.runtime_provider, provider);
      assert.equal(created.execution_access, 'full_access', 'an existing readonly session does not block selecting the next native permission');
      assert.equal(await draft.inputValue(), '第二条会话的草稿');
      const listToggle = creationPage.getByRole('button', { name: '对话列表', exact: true });
      if (await listToggle.getAttribute('aria-expanded') !== 'true') await listToggle.click();
      await creationPage.locator('.conversation-session-link').nth(1).click();
      await createPane.waitFor({ state: 'hidden' });
      assert.equal(await draft.inputValue(), '保留原会话的独立草稿');
      await showSessionDetails(creationPage);
      await boundPane.getByText('只读分析 · 原生', { exact: true }).waitFor();
      const original = await creationPage.evaluate(id => {
        const backend = JSON.parse(localStorage.getItem('managed-conversation-browser-backend'));
        return { access: backend.executionAccess[id], events: backend.events.length };
      }, originalId);
      assert.deepEqual(original, { access: 'read_only', events: 0 }, 'creating another permission preserves the original binding and sends no messages');
    } finally { await context.close(); }
  }

  const acpConnectionCases = [];
  for (const provider of ['acp.deepseek-harness', 'acp.opencode']) {
    const connectionContext = await browser.newContext({ viewport: { width: 360, height: 680 } });
    try {
      const connectionPage = await connectionContext.newPage();
      connectionPage.on('pageerror', error => errors.push(error.message));
      await connectionPage.goto(url);
      await selectExecutor(connectionPage, provider);
      await prepareConversation(connectionPage);
      await permissionTrigger(connectionPage).waitFor();
      await connectionPage.getByRole('textbox', { name: '消息', exact: true }).fill('保留连接状态验收草稿');
      const scenarios = [
        ...['stopped', 'not_started'].flatMap(state => ['new', 'turn.completed', 'turn.canceled'].map(outcome => ({ state, outcome, recovery: false }))),
        ...['stopped', 'not_started'].flatMap(state => ['active', 'turn.failed'].map(outcome => ({ state, outcome, recovery: true }))),
        ...['stale', 'retrying'].map(state => ({ state, outcome: 'turn.completed', recovery: true })),
      ];
      for (const scenario of scenarios) {
        await connectionPage.evaluate(({ state, outcome }) => {
          sessionStorage.setItem('fixture-stream-state', state);
          sessionStorage.setItem('fixture-native-interrupt', 'false');
          const key = 'managed-conversation-browser-backend', backend = JSON.parse(localStorage.getItem(key));
          const session = backend.sessions[0], turn = 'connection-lifecycle';
          backend.events = [];
          if (outcome !== 'new') {
            const append = (sequence, event_type) => backend.events.push({ session_id: session.session_id, sequence, observed_at: '1', event: { provider_event_id: `connection-${sequence}`, event_type, turn_id: turn, payload: outcome === 'turn.failed' ? { outcome: 'unknown', reason: 'native_connection_lost' } : {} } });
            append(1, 'turn.started');
            if (outcome !== 'active') append(2, outcome);
          }
          localStorage.setItem(key, JSON.stringify(backend));
        }, scenario);
        await connectionPage.reload();
        const draft = connectionPage.getByRole('textbox', { name: '消息', exact: true });
        await draft.waitFor();
        const recovery = connectionPage.getByRole('button', { name: '重新连接', exact: true });
        if (scenario.recovery) {
          await recovery.waitFor();
          const label = connectionPage.getByText(scenario.outcome === 'turn.failed'
            ? '连接中断，结果未知。核对文件和工具结果后再续聊。'
            : '连接待恢复，已保存的消息仍可查看。', { exact: true });
          await connectionPage.locator('form.workspace-conversation-compose').getByRole('status').filter({ has: label }).waitFor();
          assert.equal(await label.count(), 1);
        }
        else {
          await connectionPage.waitForFunction(() => {
            const send = document.querySelector('button[aria-label="发送"]');
            return send && !send.disabled;
          });
          assert.equal(await recovery.count(), 0);
        }
        assert.equal(await recovery.count(), scenario.recovery ? 1 : 0, `${provider}/${scenario.state}/${scenario.outcome}`);
        assert.equal(await draft.inputValue(), '保留连接状态验收草稿');
        const bounds = await readingArea(connectionPage);
        assert.equal(bounds.overflow, false);
        if (scenario.state === 'stopped' && ['turn.completed', 'turn.failed'].includes(scenario.outcome)) await connectionPage.screenshot({ path: resolve(evidence, `acp-connection-${provider.split('.')[1]}-${scenario.outcome}.png`) });
        acpConnectionCases.push({ provider, ...scenario, kind: 'browser-fixture-only', draft_preserved: true, overflow: bounds.overflow, model_requests: 0 });
      }
      await connectionPage.getByRole('button', { name: '重新连接', exact: true }).click();
      await connectionPage.getByText('会话记录已核对', { exact: true }).waitFor();
      assert.equal(await connectionPage.getByRole('textbox', { name: '消息', exact: true }).inputValue(), '保留连接状态验收草稿');
    } finally { await connectionContext.close(); }
  }
  assert.equal(acpConnectionCases.length, 24);
  writeFileSync(resolve(evidence, 'acp-connection-lifecycle-fixture.json'), JSON.stringify({ kind: 'browser-fixture-only', cases: acpConnectionCases, reconnect_action_exercised: true, model_requests: 0 }, null, 2));

  const opencodeFixtureCases = [];
  const opencodeContext = await browser.newContext({ viewport: { width: 360, height: 680 }, reducedMotion: 'reduce' });
  try {
    const modelPage = await opencodeContext.newPage();
    modelPage.on('pageerror', error => errors.push(error.message));
    await modelPage.goto(url + '?opencode-models&opencode-model-error');
    await selectExecutor(modelPage, 'acp.opencode');
    await prepareConversation(modelPage);
    await showSessionDetails(modelPage);
    const pane = modelPage.getByRole('region', { name: '会话详情', exact: true });
    const choice = pane.getByRole('combobox', { name: '切换当前对话模型', exact: true });
    const refreshSettings = pane.getByRole('button', { name: '刷新设置', exact: true });
    await pane.getByText('只读分析 · 原生', { exact: true }).waitFor();
    await pane.getByText('详细能力', { exact: true }).click();
    await pane.getByText('未开放文件写入和命令工具。', { exact: true }).waitFor();
    for (const policy of ['false', 'absent']) {
      await modelPage.evaluate(value => sessionStorage.setItem('fixture-opencode-policy', value), policy);
      await refreshSettings.click();
      await choice.waitFor();
      await pane.getByText('权限待确认', { exact: true }).waitFor();
      await pane.getByText('尚未确认工具权限。', { exact: true }).waitFor();
      assert.equal(await pane.getByText('未开放文件写入和命令工具。', { exact: true }).count(), 0);
      assert.equal(await pane.getByText('沿用原生工具、MCP 和插件配置，网络遵循执行器配置。', { exact: true }).count(), 0);
      assert.equal(await choice.inputValue(), 'himind/route-a/model-a');
      opencodeFixtureCases.push({case:`policy-verification-${policy}`,kind:'browser-fixture-only',model_requests:0});
    }
    await modelPage.evaluate(() => sessionStorage.removeItem('fixture-opencode-policy'));
    await refreshSettings.click();
    await pane.getByText('只读分析 · 原生', { exact: true }).waitFor();
    await pane.getByText('详细能力', { exact: true }).click();
    await choice.selectOption('himind/route-b/model-b');
    await pane.getByRole('button', { name: '应用模型', exact: true }).click();
    await pane.getByRole('alert').getByText('未能确认模型已更新，当前选择已保留。请刷新设置核对后再试。', { exact: true }).waitFor();
    assert.equal(await choice.inputValue(), 'himind/route-b/model-b');
    assert.equal(await modelPage.evaluate(() => sessionStorage.getItem('fixture-opencode-requested-model')), 'himind/route-b/model-b');
    assert.equal(await modelPage.evaluate(() => sessionStorage.getItem('fixture-opencode-model')), null, 'unconfirmed model change preserves the actual prior configuration');
    await modelPage.screenshot({path: resolve(evidence,'opencode-model-unconfirmed-360.png')});
    await pane.getByRole('button', { name: '应用模型', exact: true }).click();
    await pane.getByText('模型已应用', { exact: true }).waitFor();
    assert.equal(await modelPage.evaluate(() => sessionStorage.getItem('fixture-opencode-model')), 'himind/route-b/model-b');
    const bounds = await pane.evaluate(element => ({ width: innerWidth, scroll: document.documentElement.scrollWidth, panelScroll: element.scrollWidth, panelClient: element.clientWidth }));
    assert(bounds.scroll <= bounds.width + 1 && bounds.panelScroll <= bounds.panelClient + 1);
    const backend = await modelPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
    assert.equal(backend.events.length,0);assert.equal(backend.executionAccess[backend.sessions[0].session_id],'read_only');
    await modelPage.screenshot({path: resolve(evidence,'opencode-model-confirmed-360.png')});
    opencodeFixtureCases.push({case:'native-model-id-unconfirmed-and-confirmed-selection',kind:'browser-fixture-only',bounds,model_requests:0});
  } finally { await opencodeContext.close(); }
  const opencodeMissingContext = await browser.newContext({ viewport: { width: 1024, height: 768 } });
  try {
    const missing = await opencodeMissingContext.newPage();
    missing.on('pageerror', error => errors.push(error.message));
    await missing.goto(url + '?opencode-profile-missing');
    await selectExecutor(missing, 'acp.opencode');
    const draft = missing.getByRole('textbox',{name:'消息',exact:true});
    await draft.fill('OpenCode 配置不可用时保留草稿');
    await missing.getByRole('button',{name:'发送',exact:true}).click();
    await missing.getByText('所选 OpenCode 配置不可用，请到「设置 → 执行器」核对。',{exact:true}).waitFor();
    assert.equal(await draft.inputValue(),'OpenCode 配置不可用时保留草稿');
    assert.equal(await missing.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend'))?.sessions.length ?? 0),0);
    await missing.screenshot({path:resolve(evidence,'opencode-profile-missing-1024.png')});
    opencodeFixtureCases.push({case:'creation-profile-error-keeps-draft',kind:'browser-fixture-only',model_requests:0});
  } finally { await opencodeMissingContext.close(); }
  writeFileSync(resolve(evidence,'opencode-routing-fixture.json'),JSON.stringify({kind:'browser-fixture-only',cases:opencodeFixtureCases},null,2));

  async function instancePage({ query = '', preferred = 'acp.opencode', fail = false, responses = [] } = {}) {
    const context = await browser.newContext({ viewport: { width: 1024, height: 768 }, reducedMotion: 'reduce' });
    await context.addInitScript(({ preferred, fail, responses }) => {
      if (!localStorage.getItem('workspace-conversation-ui.v1:fixture-project')) localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, defaultProvider: 'acp.opencode', defaultOpenCodeInstance: preferred, drafts: {}, reading: {} }));
      if (fail && !sessionStorage.getItem('fixture-acp-profile-reads')) sessionStorage.setItem('fixture-acp-profiles-fail', 'true');
      if (responses.length && !sessionStorage.getItem('fixture-acp-profile-reads')) sessionStorage.setItem('fixture-acp-profile-responses', JSON.stringify(responses));
    }, { preferred, fail, responses });
    const page = await context.newPage();
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(url + '?instance-selection' + query);
    await showOpenCodeConfig(page);
    return { context, page, select: page.getByRole('combobox', { name: 'OpenCode 配置实例', exact: true }) };
  }
  const configuredProfile = (provider_id, enabled = true) => ({ provider_id, display_name: `配置 ${provider_id}`, executable: 'C:/Program Files/OpenCode/opencode.exe', args: ['acp'], version: 'configured-version', permission_policy: 'deny', enabled });
  const nativeFilenames = [
    { ...configuredProfile('acp.cli'), executable: 'C:/Program Files/OpenCode/opencode.exe' },
    { ...configuredProfile('acp.desktop-windows'), executable: 'C:\\Program Files\\OpenCode Desktop\\resources\\opencode-cli.exe' },
    { ...configuredProfile('acp.desktop-posix'), executable: '/opt/opencode/bin/opencode-cli' },
    { ...configuredProfile('acp.cli-posix'), executable: '/usr/local/bin/opencode' },
    { ...configuredProfile('acp.desktop-case'), executable: 'C:/Program Files/OpenCode/OPENCODE-CLI.exe' },
  ];
  const filenameInstance = await instancePage({ preferred: 'acp.desktop-windows', responses: [{ profiles: [
    ...nativeFilenames,
    { ...configuredProfile('acp.wrapper'), executable: 'node.exe' },
    { ...configuredProfile('acp.bad-args'), args: ['acp', '--help'] },
    { ...configuredProfile('acp.bad-extension'), executable: 'opencode-cli.exe.cmd' },
    { ...configuredProfile('acp.bad-name'), executable: 'my-opencode-cli.exe' },
  ] }] });
  try {
    const { page, select } = filenameInstance;
    await select.locator('option[value="acp.cli"]').waitFor({ state: 'attached' });
    assert.deepEqual(await select.locator('option').evaluateAll(options => options.map(option => option.value)), nativeFilenames.map(profile => profile.provider_id), 'native CLI and desktop names must agree with backend recognition; wrappers and different launch args remain excluded');
    assert.equal(await select.inputValue(), 'acp.desktop-windows');
    assert((await page.getByRole('region', { name: 'OpenCode 运行配置', exact: true }).innerText()).includes(nativeFilenames[1].executable));
    await prepareConversation(page);
    assert.equal(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')).runtime_instance_id), 'acp.desktop-windows');
    assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-unexpected-probe')), null);
    instanceSelectionCases.push({ case: 'native-cli-and-desktop-filenames-preserve-exact-instance-and-exclude-wrappers', accepted: nativeFilenames.map(profile => profile.provider_id), rejected: 4, models: 0, probes: 0 });
  } finally { await filenameInstance.context.close(); }
  const repeatedProvider = await instancePage({ preferred: 'acp.office' });
  try {
    const { page, select } = repeatedProvider;
    const provider = executorTrigger(page);
    await page.waitForFunction(() => !document.querySelector('select[aria-label="OpenCode 配置实例"]')?.disabled);
    assert.equal(await provider.getAttribute('aria-description'), 'OpenCode');
    assert.equal(await select.inputValue(), 'acp.office');
    const reads = await page.evaluate(() => sessionStorage.getItem('fixture-acp-profile-reads'));
    await selectExecutor(page, 'acp.opencode');
    await showOpenCodeConfig(page);
    await assert.doesNotReject(page.waitForFunction(() => {
      const instance = document.querySelector('select[aria-label="OpenCode 配置实例"]');
      return instance && !instance.disabled;
    }, undefined, { timeout: 2000 }), 'Repeated same-provider change must preserve ready instance controls');
    assert.equal(await select.inputValue(), 'acp.office');
    assert.equal(await page.getByRole('button', { name: '建立会话', exact: true }).isDisabled(), false);
    assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-acp-profile-reads')), reads);
    assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-create-count')), null);
    instanceSelectionCases.push({ case: 'repeated-same-provider-change-keeps-selected-instance-ready-without-read-or-create', models: 0, creates: 0 });
  } finally { await repeatedProvider.context.close(); }
  const selectedInstance = await instancePage();
  try {
    const { page, select } = selectedInstance;
    await select.selectOption('acp.office');
    assert.deepEqual(await select.locator('option').evaluateAll(options => options.map(option => option.value)), ['acp.opencode', 'acp.office', 'acp.disabled']);
    assert.equal(await select.locator('option[value="acp.disabled"]').isDisabled(), true);
    await prepareConversation(page);
    await permissionTrigger(page).waitFor();
    await page.getByRole('textbox', { name: '消息', exact: true }).fill('旧会话草稿保持');
    const input = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
    assert.equal(input.runtime_instance_id, 'acp.office'); assert.equal(input.execution_access, 'read_only');
    await showSessionDetails(page);
    await page.getByRole('region', { name: '会话详情', exact: true }).locator('summary').filter({ hasText: '执行器实例 · 已绑定' }).click();
    await page.getByRole('region', { name: '会话详情', exact: true }).getByText('acp.office', { exact: true }).waitFor();
    await page.reload();
    await permissionTrigger(page).waitFor();
    assert.equal(await page.getByRole('textbox', { name: '消息', exact: true }).inputValue(), '旧会话草稿保持');
    await page.getByRole('button', { name: '新建对话', exact: true }).click();
    await showOpenCodeConfig(page);
    assert.equal(await page.getByRole('combobox', { name: 'OpenCode 配置实例', exact: true }).inputValue(), 'acp.office');
    await page.getByRole('combobox', { name: 'OpenCode 配置实例', exact: true }).selectOption('acp.opencode');
    await page.keyboard.press('Escape');
    const historyToggle = page.getByRole('button', { name: '对话列表', exact: true });
    if (await historyToggle.getAttribute('aria-expanded') !== 'true') await historyToggle.click();
    await page.locator('.conversation-session-link').first().click();
    assert.equal(await page.getByRole('textbox', { name: '消息', exact: true }).inputValue(), '旧会话草稿保持');
    const data = await page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
    assert.equal(data.runtimeInstances[data.sessions[0].session_id], 'acp.office'); assert.equal(data.events.length, 0);
    assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-unexpected-probe')), null);
    instanceSelectionCases.push({ case: 'exact-native-profile-create-preference-reload-and-existing-binding', models: 0, probes: 0 });
  } finally { await selectedInstance.context.close(); }
  for (const scenario of [{ name: 'empty', query: '&instance-profiles-empty', text: '没有找到 OpenCode，请到「设置 → 执行器」检查。' }, { name: 'missing', preferred: 'acp.removed', text: '所选配置不存在或不再是 OpenCode 原生配置，请核对后主动选择。' }, { name: 'disabled', preferred: 'acp.disabled', text: '所选配置已停用，请启用或主动选择其他配置。' }, { name: 'failed', fail: true, text: 'OpenCode 配置读取失败，请在运行配置中重试。' }]) {
    const fixture = await instancePage(scenario);
    try {
      const { page, select } = fixture;
      await page.getByRole('region', { name: 'OpenCode 运行配置', exact: true }).getByText(scenario.text, { exact: true }).waitFor();
      assert.equal(await page.getByRole('button', { name: '建立会话', exact: true }).isDisabled(), true);
      const draft = page.getByRole('textbox', { name: '消息', exact: true }); await draft.fill('配置不可用时仍可编辑草稿');
      assert.equal(await page.getByRole('button', { name: '发送', exact: true }).isDisabled(), true);
      assert.equal(await select.inputValue(), scenario.preferred || 'acp.opencode');
      await showOpenCodeConfig(page);
      if (scenario.fail) {
        await page.evaluate(() => sessionStorage.removeItem('fixture-acp-profiles-fail'));
        await page.getByRole('button', { name: '刷新 OpenCode 配置', exact: true }).click();
        await page.waitForFunction(() => !document.querySelector('button.conversation-prepare-session').disabled);
      } else if (scenario.name !== 'empty') await select.selectOption('acp.opencode');
      assert.equal(await draft.inputValue(), '配置不可用时仍可编辑草稿');
      assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-create-count')), null);
      await page.screenshot({ path: resolve(evidence, `instance-${scenario.name}-1024.png`) });
      instanceSelectionCases.push({ case: `${scenario.name}-no-fallback-keeps-draft`, models: 0, creates: 0 });
    } finally { await fixture.context.close(); }
  }
  const staleInstance = await instancePage({ preferred: 'acp.office' });
  try {
    const { page, select } = staleInstance;
    await select.selectOption('acp.office');
    await page.evaluate(profile => sessionStorage.setItem('fixture-acp-profiles', JSON.stringify([profile])), configuredProfile('acp.opencode'));
    await page.getByRole('button', { name: '刷新 OpenCode 配置', exact: true }).click();
    await page.getByRole('region', { name: 'OpenCode 运行配置', exact: true }).getByText('所选配置不存在或不再是 OpenCode 原生配置，请核对后主动选择。', { exact: true }).waitFor();
    assert.equal(await select.inputValue(), 'acp.office'); assert.equal(await page.getByRole('button', { name: '建立会话', exact: true }).isDisabled(), true);
    instanceSelectionCases.push({ case: 'refresh-does-not-replace-missing-selected-instance', creates: 0 });
  } finally { await staleInstance.context.close(); }
  const racingInstance = await instancePage({ responses: [{ hold: true, profiles: [configuredProfile('acp.stale')] }, { profiles: [configuredProfile('acp.opencode')] }] });
  try {
    const { page } = racingInstance;
    await selectExecutor(page, 'personal.codex');
    await selectExecutor(page, 'acp.opencode');
    await showOpenCodeConfig(page);
    await page.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-acp-profile-completed') || '[]').includes(2));
    await page.evaluate(() => window.dispatchEvent(new Event('fixture-release-profiles')));
    await page.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-acp-profile-completed') || '[]').length === 2);
    assert.deepEqual(await page.getByRole('combobox', { name: 'OpenCode 配置实例', exact: true }).locator('option').evaluateAll(options => options.map(option => option.value)), ['acp.opencode']);
    instanceSelectionCases.push({ case: 'late-profile-response-cannot-replace-newer-selection-snapshot', creates: 0 });
  } finally { await racingInstance.context.close(); }
  const pendingId = 'acp.' + 'a'.repeat(64);
  const pendingInstance = await instancePage({ preferred: pendingId, query: '&instance-create-uncertain', responses: [{ profiles: [configuredProfile(pendingId)] }] });
  try {
    const { page, select } = pendingInstance;
    await page.setViewportSize({ width: 360, height: 680 });
    // Verify the create receipt warning in the compact layout.
    await page.locator('.workspace-conversations-body.is-single-pane').waitFor();
    await select.selectOption(pendingId);
    await prepareConversation(page);
    await page.getByText(`新对话创建结果待核对，请先核对再发送。草稿可继续编辑。 · ${pendingId}`, { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false, 'long pending instance ID must fit the compact window');
    await page.reload();
    await page.getByText(`新对话创建结果待核对，请先核对再发送。草稿可继续编辑。 · ${pendingId}`, { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem('workspace-conversation-pending.v1:fixture-project')).runtime_instance_id), pendingId);
    await page.evaluate(() => sessionStorage.setItem('fixture-instance-receipt-visible', 'true'));
    await page.getByRole('button', { name: '刷新状态', exact: true }).click();
    await page.getByRole('button', { name: '刷新状态', exact: true }).waitFor({ state: 'detached' });
    assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-create-count')), '1');
    instanceSelectionCases.push({ case: 'pending-create-retains-instance-and-reconciles-without-resend', creates: 1, models: 0 });
  } finally { await pendingInstance.context.close(); }
  for (const theme of ['light', 'dark']) {
    const fixture = await instancePage({ preferred: 'acp.office' });
    try {
      const { page, select } = fixture;
      await page.emulateMedia({ colorScheme: theme, reducedMotion: 'reduce' });
      await select.selectOption('acp.office');
      for (const width of [320, 360, 768, 1024, 1440]) {
        await page.setViewportSize({ width, height: 850 });
        await waitForSettingsLayout(page);
        await select.scrollIntoViewIfNeeded();
        const geometry = await page.getByRole('region', { name: 'OpenCode 运行配置', exact: true }).evaluate(element => {
          const r = element.getBoundingClientRect(), button = element.querySelector('.conversation-profile-refresh'), style = getComputedStyle(button), hit = button.getBoundingClientRect();
          const luminance = value => value.match(/[\d.]+/g).slice(0, 3).map(Number).map(channel => { const v = channel / 255; return v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4; }).reduce((sum, channel, index) => sum + channel * [.2126, .7152, .0722][index], 0);
          const fg = luminance(style.color), bg = luminance(style.backgroundColor);
          return { width: innerWidth, left: r.left, right: r.right, height: r.height, refresh: { color: style.color, background: style.backgroundColor, height: hit.height, contrast: (Math.max(fg, bg) + .05) / (Math.min(fg, bg) + .05) }, scroll: element.scrollWidth, client: element.clientWidth, document: document.documentElement.scrollWidth };
        });
        assert(geometry.left >= 0 && geometry.right <= width + 1 && geometry.scroll <= geometry.client + 1 && geometry.document <= width + 1, JSON.stringify(geometry));
        assert(geometry.refresh.height >= 44 && geometry.refresh.contrast >= 4.5, JSON.stringify(geometry.refresh));
        if (width === 360 || width === 1024) await page.screenshot({ path: resolve(evidence, `instance-settings-${theme}-${width}.png`) });
        instanceSelectionCases.push({ case: 'selector-layout', theme, width, geometry, kind: 'browser-fixture-only' });
      }
      await select.press('Escape');
      assert.equal(await executorTrigger(page).evaluate(element => element === document.activeElement), true);
    } finally { await fixture.context.close(); }
  }
  writeFileSync(resolve(evidence, 'instance-selection-fixture.json'), JSON.stringify({ kind: 'browser-fixture-only', cases: instanceSelectionCases, models: 0 }, null, 2));

  const stopContext = await browser.newContext({ viewport: { width: 1013, height: 675 } });
  const stopPage = await stopContext.newPage();
  stopPage.on('pageerror', error => errors.push(error.message));
  await stopPage.addInitScript(() => {
    if (localStorage.getItem('managed-conversation-browser-backend')) return;
    const sid = 'managed:stop-tools';
    const events = [
      ['turn.started', {}],
      ['message.user', { content: '只等待的合成命令' }],
      ['tool.started', { label: '执行命令', activity_id: 'delayed-command' }],
      ['turn.canceled', {}],
    ].map(([event_type, payload], index) => ({ session_id: sid, sequence: index + 1, observed_at: '1',
      event: { provider_event_id: String(index), turn_id: 'canceled-turn', event_type, payload } }));
    localStorage.setItem('managed-conversation-browser-backend', JSON.stringify({ events, receipts: {}, interrupted: [],
      executionAccess: { [sid]: 'workspace_tools_unelevated' },
      sessions: [{ session_id: sid, runtime_provider: 'personal.codex', project_id: 'fixture-project', workspace_ref: 'C:/fixture/项目目录', provider_session_id: 'fixture' }] }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: sid, drafts: {}, reading: {} }));
  });
  await stopPage.goto(`${url}?stop-confirmation-pending=1`);
  await stopPage.getByText('本轮生成已停止；已启动的命令可能继续运行。', { exact: true }).waitFor();
  await showSessionDetails(stopPage);
  await stopPage.getByRole('region', { name: '会话详情', exact: true }).getByText('详细能力', { exact: true }).click();
  await stopPage.getByText(/已启动的命令可能在本轮停止后继续运行/).waitFor();
  await stopPage.screenshot({ path: resolve(evidence, 'codex-stop-boundary-compact.png') });
  await stopPage.evaluate(() => {
    const key = 'managed-conversation-browser-backend';
    const backend = JSON.parse(localStorage.getItem(key));
    const sid = backend.sessions[0].session_id;
    const additions = [
      ['new-turn', 'turn.started', {}],
      ['new-turn', 'message.user', { content: '新一轮上下文' }],
      ['canceled-turn', 'tool.completed', { activity_id: 'delayed-command', outcome: 'succeeded', review: {
        version: 1, kind: 'command_result', origin: 'codex', cwd: '.', command: 'Start-Sleep -Seconds 45',
        output: '迟到的原生命令结果', exit_code: 0, truncated: false,
      } }],
    ];
    for (const [turn_id, event_type, payload] of additions) {
      const sequence = backend.events.length + 1;
      backend.events.push({ session_id: sid, sequence, observed_at: '2',
        event: { provider_event_id: String(sequence), turn_id, event_type, payload } });
    }
    localStorage.setItem(key, JSON.stringify(backend));
  });
  await stopPage.reload();
  const newStop = stopPage.getByRole('button', { name: '停止本轮', exact: true });
  await newStop.waitFor();
  assert.equal(await newStop.getAttribute('title'), '停止本轮生成；已启动命令可能继续运行');
  assert.equal(await stopPage.getByText('本轮生成已停止；已启动的命令可能继续运行。', { exact: true }).count(), 0);
  await stopPage.locator('.managed-tool-result > summary').filter({ hasText: '退出码 0' }).click();
  await stopPage.getByRole('region', { name: '命令结果', exact: true }).getByText('迟到的原生命令结果', { exact: true }).waitFor();
  await newStop.click();
  await stopPage.getByText('正在等待执行器确认停止', { exact: true }).waitFor();
  assert.equal(await stopPage.getByText('本轮生成已停止；已启动的命令可能继续运行。', { exact: true }).count(), 0);
  await stopPage.evaluate(() => window.dispatchEvent(new Event('fixture-confirm-stop')));
  await stopPage.getByText('本轮生成已停止；已启动的命令可能继续运行。', { exact: true }).waitFor();
  await stopPage.getByText('停止请求已接受。', { exact: true }).waitFor();
  assert.equal(await stopPage.getByText('正在等待执行器确认停止', { exact: true }).count(), 0, 'canceled turn must not retain a waiting-confirmation notice');
  const finalStop = await stopPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.deepEqual(finalStop.interrupted, ['new-turn'], 'late old command never changes the stopped turn');
  await stopContext.close();

  const unifiedContext = await browser.newContext({ viewport: { width: 1376, height: 862 } });
  const unified = await unifiedContext.newPage();
  unified.on('pageerror', error => errors.push(error.message));
  await unified.goto(url + '?unified-entry=1&target=home&multiple-projects');
  await unified.getByRole('heading', { name: '开始新对话' }).waitFor();
  await unified.getByRole('combobox', { name: '项目', exact: true }).selectOption('fixture-project');
  await unified.getByRole('button', { name: '新建对话', exact: true }).waitFor();
  await unified.reload();
  await unified.getByRole('button', { name: '新建对话', exact: true }).waitFor();
  await unified.goto(url + '?unified-entry=1&target=project');
  await unified.getByRole('button', { name: '新建对话', exact: true }).waitFor();
  assert.equal(await executorTrigger(unified).getAttribute('aria-description'), 'Codex');
  await executorTrigger(unified).click();
  assert.deepEqual(await unified.locator('[data-executor]').evaluateAll(options => options.map(option => option.dataset.executor)), ['personal.codex', 'personal.claude', 'acp.deepseek-harness', 'acp.opencode']);
  await unified.keyboard.press('Escape');
  await prepareConversation(unified);
  await permissionTrigger(unified).waitFor();
  const unifiedDraft = unified.getByRole('textbox', { name: '消息', exact: true });
  await unifiedDraft.fill('保留根目录的草稿');
  const rootCreated = await unified.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
  assert.equal(rootCreated.workspace_root, 'C:/fixture/项目目录');
  await unified.getByRole('button', { name: '打开指定子目录', exact: true }).click();
  await unified.getByRole('heading', { name: '想在这个工作区做什么？', exact: true }).waitFor();
  await unifiedDraft.waitFor();
  assert.equal(await unifiedDraft.inputValue(), '', 'an explicit new directory never opens the draft from a different root');
  assert.equal(await unified.getByRole('log', { name: '对话消息' }).count(), 0, 'the child opens in a new composer');
  await prepareConversation(unified);
  await permissionTrigger(unified).waitFor();
  await unifiedDraft.fill('子目录的独立草稿');
  const childCreated = await unified.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
  assert.equal(childCreated.project_id, 'fixture-project');
  assert.equal(childCreated.workspace_root, 'C:/fixture/项目目录/嵌套工作区');
  assert.equal(await unified.locator('iframe').count(), 0);
  assert.equal(await unified.evaluate(() => sessionStorage.getItem('fixture-retired-start-called')), null);
  await unified.screenshot({ path: resolve(evidence, 'unified-project-deep-link.png') });
  await unified.goto(url + '?unified-entry=1&target=extension');
  await unifiedDraft.waitFor();
  assert.equal(await unifiedDraft.inputValue(), '子目录的独立草稿');
  assert.equal(await unified.locator('.conversation-project-toggle[aria-current="location"]').innerText(), '项目会话夹具');
  await unified.goto(url + '?unified-entry=1&target=missing');
  await unified.getByRole('heading', { name: '关联工作目录' }).waitFor();
  assert.equal(await unified.getByRole('button', { name: '新建对话', exact: true }).count(), 0);
  await unified.screenshot({ path: resolve(evidence, 'unified-unregistered-directory.png') });
  await unified.goto(url);
  await unified.evaluate(() => {
    const sid = 'managed:retired-history';
    const session = { session_id: sid, runtime_provider: 'himind.builtin', project_id: 'fixture-project', workspace_ref: 'C:/fixture/项目目录', provider_session_id: 'retired-native' };
    localStorage.setItem('managed-conversation-browser-backend', JSON.stringify({ sessions: [session], receipts: {}, interrupted: [], events: [
      { session_id: sid, sequence: 1, observed_at: '1794981081', event: { event_type: 'message.assistant', provider_event_id: 'legacy-message', turn_id: 'legacy-turn', payload: { content: '保留下来的内置会话历史。' } } }
    ] }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, defaultProvider: 'himind.builtin', selectedSessionId: sid, drafts: {}, reading: {} }));
  });
  await unified.reload();
  await unified.getByText('还没有对话，发送消息即可新建。').waitFor();
  assert.equal(await unified.getByText('保留下来的内置会话历史。', { exact: true }).count(), 0);
  assert.equal(await unifiedDraft.isEnabled(), true);
  assert.equal(await unified.getByRole('button', { name: '发送', exact: true }).isDisabled(), true);
  assert.equal(await executorTrigger(unified).count(), 1);
  await unified.screenshot({ path: resolve(evidence, 'retired-history-excluded-from-entry.png') });
  await prepareConversation(unified);
  await unified.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')).runtime_provider === 'personal.codex');
  await unifiedContext.close();

  const layoutContext = await browser.newContext();
  const layoutPage = await layoutContext.newPage();
  layoutPage.on('pageerror', error => errors.push(error.message));
  await layoutPage.goto(url + '?unified-entry=1&target=project&visual-only=1');
  await layoutPage.evaluate(() => {
    const sid = 'managed:visual-normal';
    const session = { session_id: sid, runtime_provider: 'personal.codex', project_id: 'fixture-project', workspace_ref: 'C:/fixture/项目目录', provider_session_id: 'visual-native' };
    const content = [
      ['message.user', '任务列表切换筛选时会跳回第一页，能帮我看下原因吗？'],
      ['message.assistant', '列表分别更新筛选条件和页码时，旧请求可能会把页码和结果写回。\n\n可以一起更新筛选条件和页码，再跳过过期请求的返回结果。'],
      ['message.user', '也帮我整理一下这两个场景的验收步骤。'],
      ['message.assistant', '1. 从第 3 页切换筛选条件，确认新结果从第 1 页显示。\n2. 快速连续切换两次筛选，最终结果应只对应最后一次选择。']
    ];
    localStorage.setItem('managed-conversation-browser-backend', JSON.stringify({ sessions: [session], receipts: {}, interrupted: [], events: content.map(([kind, text], index) => ({
      session_id: sid, sequence: index + 1, observed_at: '1794981081', event: { event_type: kind, provider_event_id: 'visual-' + index, turn_id: 'visual-turn-' + index, payload: { content: text } }
    })) }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: sid, drafts: { [sid]: '下一步检查旧请求的返回结果。' }, reading: {} }));
  });
  await layoutPage.reload();
  await layoutPage.getByText('也帮我整理一下这两个场景的验收步骤。', { exact: true }).waitFor();
  const layoutGeometry = [];
  for (const [width, height] of [[360, 768], [768, 800], [1013, 675], [1024, 768], [1376, 862], [1440, 900]]) {
    await layoutPage.setViewportSize({ width, height });
    await layoutPage.getByRole('textbox', { name: '消息', exact: true }).waitFor();
    const metrics = await readingArea(layoutPage);
    const action = await composerBounds(layoutPage.getByRole('button', { name: '发送', exact: true }));
    assert.ok(!metrics.overflow && action.inside && action.hit, 'layout retains operable composer at ' + width);
    assert.ok(Math.abs(metrics.transcript.left - metrics.card.left) <= 1 && Math.abs(metrics.transcript.right - metrics.card.right) <= 1, 'reading and composing edges agree at ' + width);
    layoutGeometry.push({ width, height, ...metrics, action: action.action });
    await layoutPage.screenshot({ path: resolve(evidence, 'conversation-layout-' + width + 'x' + height + '.png') });
  }
  writeFileSync(resolve(evidence, 'layout-matrix.json'), JSON.stringify(layoutGeometry, null, 2));
  await layoutContext.close();

  assert.deepEqual(errors, []);
  const cases = ['empty', 'create', 'two-turns', 'exact-stop', 'per-session-draft-switch', 'selected-session-reload', 'long-transcript-reading-position-reload', 'uncertain-reload-reconcile-no-resend', 'definite-rejection-keeps-draft-without-retry', 'live-tool-start-and-correlated-failure', 'markdown-and-clipboard', 'controlled-links-and-no-remote-fetch', 'ai-entry-shared-state-and-registry-retry', 'conversation-home-restores-the-last-selected-project', 'live-markdown-preview-replaced-by-durable-item-before-turn-end'];
  cases.push('running-draft-enter-inserts-line-without-queueing');
  cases.push('rename-and-reset-automatic-title', 'unicode-title-search-and-no-matches', 'pin-order-persists-after-reload', 'archive-restore-keeps-native-binding-and-draft', 'organization-error-keeps-state-and-allows-retry');
  cases.push('1201-event-recent-page-is-bounded', 'backfill-anchor-stability-and-200-event-cap', 'distant-anchor-reload-with-two-bounded-reads', 'active-turn-control-outside-history-window', 'return-to-latest-includes-concurrent-arrival', 'creation-default-persists-without-changing-current-executor');
  cases.push('settings-only-read-on-open', 'current-model-is-distinct-from-new-default', 'creation-executor-does-not-change-current-model', 'settings-error-and-explicit-retry', 'unknown-model-is-not-invented', 'settings-rejects-mismatched-session', 'late-model-settings-do-not-cross-sessions', 'settings-retains-input-space-and-draft');
  cases.push('recorded-executor-path-configured-and-observed-version-are-distinct', 'recorded-executor-long-path-and-hash-fit-ten-viewports', 'legacy-executor-remains-unbound', 'unavailable-executor-record-does-not-invent-facts', 'recorded-executor-survives-native-settings-error-without-a-model-call');
  cases.push('pending-human-input-independent-of-history-and-reload', 'pending-human-input-clears-on-session-switch-and-withdrawal');
  cases.push('uncertain-send-isolated-and-two-receipts-reconciled-independently', 'uncertain-create-keeps-existing-composer-available');
  cases.push('claude-provider-identity-turn-scoped-stop-and-restore', 'claude-auth-failure-remains-retryable');
  cases.push(...['read_only', 'workspace_write', 'full_access'].map(mode => `harness-authentication-${mode}-guidance-binding-draft-and-no-replay`));
  cases.push('native-loss-remains-unknown-and-allows-explicit-new-draft-without-replay');
  cases.push('claude-file-selection-for-one-send-only', 'claude-file-selection-error-is-visible');
  cases.push('codex-image-unsupported-capability-explained', 'codex-image-dialog-cancel-keeps-composer-clean', 'codex-image-stays-with-its-draft-and-clear-revokes-the-grant', 'codex-image-sent-once-and-only-count-is-persisted', 'codex-image-outside-workspace-error-is-visible');
  cases.push('workspace-default-composer-action-fits', 'minimum-workspace-composer-remains-keyboard-and-pointer-operable', 'narrow-composer-action-fits');
  cases.push('project-chat-uses-main-surface', 'collapse-list-returns-reading-width', 'minimum-window-single-pane-and-draft-preservation', 'return-to-workspace-restores-draft-and-navigation-focus', 'conversation-menu-keyboard-escape-restores-focus');
  cases.push('handoff-filters-foreign-sessions-and-keeps-bounded-durable-text', 'handoff-preserves-existing-draft', 'handoff-stages-without-send-and-restores-target-draft');
  cases.push('handoff-refuses-pending-human-input-and-uncertain-delivery', 'handoff-preview-fits-compact-window', 'executor-capabilities-are-on-demand');
  cases.push('capability-entry-is-visible-in-compact-settings-before-scrolling');
  cases.push('host-file-evidence-is-optional-and-verified-before-render', 'file-diff-is-on-demand-keyboard-operable-and-copyable',
    'diff-content-is-literal-and-does-not-execute-html', 'expanded-diff-fits-compact-transcript-and-keeps-composer-operable', 'review-expansion-does-not-cross-sessions-and-unchanged-file-is-explicit');
  cases.push('native-edit-result-is-paired-success-only-and-literal', 'native-fragments-claim-neither-file-hash-nor-check', 'native-review-keyboard-toggle-and-compact-composer-remain-operable');
  cases.push('codex-tools-require-explicit-creation-choice-and-report-sandbox', 'codex-tool-permission-survives-reload-without-becoming-creation-default', 'codex-access-does-not-leak-to-other-providers-and-compact-composer-stays-operable');
  cases.push('codex-native-read-only-explicit-create-restore-and-summary', 'codex-native-workspace-write-explicit-create-restore-and-summary', 'codex-native-full-access-explicit-create-restore-and-summary',
    'codex-native-permissions-are-keyboard-selectable', 'codex-native-new-session-never-inherits-the-previous-grant', 'codex-native-summary-keeps-external-tool-network-and-approval-boundaries',
    'codex-native-settings-light-dark-geometry-at-320-360-768-1024-1440');
  cases.push('codex-native-diff-and-failed-command-are-reviewable', 'dsh-output-does-not-imply-exit-status', 'native-command-review-preserves-compact-composer');
  cases.push('result-sidebar-reuses-verified-evidence', 'result-and-history-panes-resize', 'result-file-and-draft-survive-narrow-drawer', 'result-sidebar-restores-focus-and-opens-verified-artifact-run', 'workbench-docks-at-1024-and-restores-the-current-session-sidebar', 'artifact-preview-renders-pdf-pages-markdown-code-and-image');
  cases.push('workspace-browser-real-local-http-back-forward-refresh-multiple-tabs', 'workspace-document-and-terminal-tabs', 'workspace-full-view-and-per-chat-tab-restoration');
  cases.push('claude-native-read-only-create-restore-and-summary', 'claude-native-full-access-create-restore-and-summary',
    'claude-native-workspace-sandbox-unavailable', 'claude-native-new-session-keeps-legacy-default-without-upgrading-existing',
    'claude-native-settings-light-dark-geometry-at-320-360-768-1024-1440', 'claude-native-no-legacy-file-grants',
    'claude-native-stop-command-boundary-matches-mode', 'claude-command-output-does-not-imply-exit-status-or-cwd');
  cases.push('harness-three-native-permissions-explicit-create-restore-and-summary',
    'harness-new-session-resets-to-explicit-readonly-without-changing-existing-binding',
    'harness-settings-light-dark-geometry-at-320-360-768-1024-1440',
    'harness-write-busy-preserves-draft-and-never-resends-on-reload', 'harness-unknown-access-is-not-displayed-as-readonly',
    'existing-harness-session-can-create-full-access-without-mutating-binding-or-draft');
  cases.push('codex-stop-discloses-command-boundary', 'late-command-result-stays-with-canceled-turn', 'new-turn-stop-ignores-late-previous-command');
  cases.push('codex-write-busy-preserves-draft-and-never-resends-on-reload');
  cases.push('existing-codex-readonly-session-can-create-full-access-without-mutating-binding-or-draft',
    'existing-claude-readonly-session-can-create-full-access-without-mutating-binding-or-draft',
    'creation-and-bound-settings-are-exclusive-and-escape-restores-their-own-trigger',
    'selecting-history-closes-creation-settings', 'existing-session-creation-geometry-light-dark-at-320-360-1024');
  cases.push('conversation-layout-matrix-360-768-1013-1024-1376-1440', 'reply-copy-includes-complete-markdown', 'new-dialog-defaults-to-codex-and-excludes-retired-provider', 'unified-project-and-extension-deep-links-honor-requested-directory', 'explicit-child-directory-does-not-open-remembered-other-root', 'unregistered-directory-does-not-create-a-fake-workspace', 'retired-history-is-excluded-from-entry-and-list', 'unified-entry-never-starts-retired-transport-or-iframe', 'auto-growing-draft-is-bounded', 'transcript-and-composer-share-exact-edges');
  cases.push('harness-idle-after-settled-turn-hides-reconnect', 'harness-interrupted-turn-preserves-recovery');
  cases.push(...instanceSelectionCases.filter(item => item.case !== 'selector-layout').map(item => item.case), 'specific-instance-selector-light-dark-layout-at-five-widths');
  cases.push(...composerModelCases);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', cases, executorRecordCases, instanceSelectionCases, geometry, settingsGeometry, capabilityEntryGeometry, reviewGeometry, reviewComposer, nativeGeometry, nativeComposer, nativeAccessCases, nativeAccessGeometry, existingCreationGeometry, restoredTop, errors }, null, 2));
  console.log(`managed conversation browser fixture: ${cases.length} scenarios passed`);
} finally { await browser.close(); await server.close(); previewServer.close(); }
