import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.MANAGED_CONVERSATION_EVIDENCE || resolve(root, '../target/managed-conversation-browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false, plugins: [react(), { name: 'managed-conversation-fixture', configureServer(vite) { vite.middlewares.use('/__conversation', async (_request, response) => { response.setHeader('Content-Type', 'text/html'); response.end(await vite.transformIndexHtml('/__conversation', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>')); }); } }], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const errors = [];
async function creationProvider(page) {
  const settings = page.getByRole('button', { name: '新建设置', exact: true });
  if (await settings.getAttribute('aria-expanded') !== 'true') await settings.click();
  return page.getByRole('combobox', { name: '对话执行器' });
}
async function menuAction(page, name) {
  const menu = page.locator('.workspace-conversation-menu');
  if (await menu.getAttribute('open') === null) await menu.locator('summary').click();
  return menu.getByRole('button', { name, exact: true });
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
    await harness.goto(`${url}?fixture-stream=stopped&harness-idle=${outcome}`);
    await (await creationProvider(harness)).selectOption('acp.deepseek-harness');
    await harness.getByRole('button', { name: '新建对话', exact: true }).click();
    const draft = harness.getByRole('textbox', { name: '消息', exact: true });
    await draft.fill('验证原生 Harness 连接状态');
    await harness.getByRole('button', { name: '发送', exact: true }).click();
    const reconnect = harness.getByRole('button', { name: '重新连接', exact: true });
    if (outcome === 'unknown') {
      await harness.getByText('连接中断，结果未知。', { exact: false }).waitFor();
      await reconnect.first().waitFor();
    } else {
      await harness.getByText('DeepSeek Harness 认证失败，请检查会话模型和官方客户端登录。', { exact: true }).waitFor();
      assert.equal(await reconnect.count(), 0, 'settled Harness has no persistent stream to reconnect');
    }
    await harness.close();
  }
  await page.goto(url);
  await page.getByText('还没有对话，选择目录后新建。').waitFor();
  await (await creationProvider(page)).selectOption('personal.codex');
  await page.getByRole('button', { name: '新建对话' }).click();
  const input = page.getByRole('textbox', { name: '消息', exact: true });
  await input.fill('第一轮：只返回建议');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.getByText('运行中可写草稿，完成后发送', { exact: true }).waitFor();
  await input.fill('运行中草稿');
  await input.press('Enter');
  assert.equal(await input.inputValue(), '运行中草稿\n');
  assert.equal(await page.getByRole('button', { name: '发送', exact: true }).count(), 0);
  assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).events.filter(row => row.event.event_type === 'message.user').length), 1);
  await page.getByRole('button', { name: '停止本轮' }).click();
  await page.getByText('本轮已停止', { exact: true }).waitFor();
  const conversationList = page.locator('.workspace-conversations-list > button');
  await input.fill('保留在第一个会话的草稿');
  await page.getByRole('button', { name: '新建对话' }).click();
  await page.getByRole('textbox', { name: '消息', exact: true }).waitFor();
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
  assert.ok(saved.drafts[selectedBeforeReload] === '保留在第二个会话的草稿');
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
  await page.waitForFunction(() => document.querySelector('.workspace-conversations-list > button[aria-pressed="false"]:not(:disabled)'));
  const pendingKey = 'workspace-conversation-pending.v1:fixture-project';
  const firstPending = await page.evaluate(key => JSON.parse(localStorage.getItem(key)), pendingKey);
  assert.equal(firstPending.additional, undefined, 'one request still uses the legacy persisted shape');
  assert.equal(await input.isDisabled(), true);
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
  assert.equal(await input.inputValue(), '投递待核对');
  assert.equal(await input.isDisabled(), true);
  await page.getByRole('button', { name: '核对投递' }).click();
  await page.getByRole('button', { name: '停止本轮' }).click();
  await page.getByText('本轮已停止', { exact: true }).waitFor();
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
  await page.getByText('新对话创建结果待核对').waitFor();
  assert.equal(await page.getByRole('button', { name: '新建对话' }).isDisabled(), true);
  assert.equal(await input.isEnabled(), true);
  await page.getByRole('button', { name: '核对创建' }).click();
  await page.getByText('投递结果仍待确认，消息未重新发送。').waitFor();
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
  await richPage.getByRole('button', { name: '复制回复', exact: true }).click();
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
  await richPage.goto(`${url}?ai-entry=1&registry-error=1`);
  await richPage.getByRole('alert').filter({ hasText: '无法读取项目，请重试。' }).waitFor();
  await richPage.getByRole('button', { name: '重试', exact: true }).click();
  await richPage.getByRole('combobox', { name: '项目', exact: true }).selectOption({ label: '项目会话夹具' });
  await richPage.getByRole('heading', { name: '回答标题' }).waitFor();
  assert.equal(await richPage.getByRole('textbox', { name: '消息', exact: true }).inputValue(), '两个入口共用这份草稿');
  await richPage.screenshot({ path: resolve(evidence, 'ai-entry-fixture.png') });
  await richContext.close();
  const organizationContext = await browser.newContext({ viewport: { width: 1200, height: 850 } });
  const organize = await organizationContext.newPage();
  organize.on('pageerror', error => errors.push(error.message));
  await organize.goto(url);
  await (await creationProvider(organize)).selectOption('personal.codex');
  await organize.getByRole('button', { name: '新建对话' }).click();
  const organizeDraft = organize.getByRole('textbox', { name: '消息', exact: true });
  await organizeDraft.fill('归档恢复保留中文草稿');
  async function renameConversation(title) {
    await (await menuAction(organize, '重命名')).click();
    await organize.getByRole('textbox', { name: '会话标题', exact: true }).fill(title);
    await organize.getByRole('button', { name: '保存标题' }).click();
    await organize.getByRole('textbox', { name: '会话标题', exact: true }).waitFor({ state: 'detached' });
  }
  await renameConversation('ÉTÉ 中文复核');
  await organize.getByRole('button', { name: '新建对话' }).click();
  await renameConversation('普通对话');
  const organizationList = organize.locator('.workspace-conversations-list > button');
  await organizationList.filter({ hasText: 'ÉTÉ 中文复核' }).click();
  assert.equal(await organizeDraft.inputValue(), '归档恢复保留中文草稿');
  await (await menuAction(organize, '置顶')).click();
  await (await menuAction(organize, '取消置顶')).waitFor();
  assert.ok((await organizationList.first().innerText()).includes('ÉTÉ 中文复核'));
  await organize.getByRole('searchbox', { name: '搜索对话' }).fill('été 中文');
  await organize.waitForFunction(() => document.querySelectorAll('.workspace-conversations-list > button').length === 1);
  assert.ok((await organizationList.first().innerText()).includes('ÉTÉ 中文复核'));
  await organize.getByRole('searchbox', { name: '搜索对话' }).fill('不存在的标题');
  await organize.getByText('没有匹配的对话。', { exact: true }).waitFor();
  await organize.getByRole('searchbox', { name: '搜索对话' }).fill('');
  await organizationList.filter({ hasText: 'ÉTÉ 中文复核' }).click();
  await (await menuAction(organize, '归档')).click();
  await organizationList.filter({ hasText: 'ÉTÉ 中文复核' }).waitFor({ state: 'detached' });
  await organize.getByRole('combobox', { name: '对话状态' }).selectOption('archived');
  await (await menuAction(organize, '恢复会话')).waitFor();
  assert.equal(await organizeDraft.inputValue(), '归档恢复保留中文草稿');
  await organize.screenshot({ path: resolve(evidence, 'archived-conversation-fixture.png') });
  await (await menuAction(organize, '恢复会话')).click();
  await organize.getByText('还没有归档的对话。', { exact: true }).waitFor();
  await organize.getByRole('combobox', { name: '对话状态' }).selectOption('active');
  await (await menuAction(organize, '取消置顶')).waitFor();
  await organize.reload();
  await (await menuAction(organize, '取消置顶')).waitFor();
  assert.equal(await organizeDraft.inputValue(), '归档恢复保留中文草稿');
  await organize.goto(`${url}?organization-error=1`);
  await (await menuAction(organize, '取消置顶')).click();
  await organize.getByRole('alert').filter({ hasText: '操作未完成' }).waitFor();
  assert.equal(await (await menuAction(organize, '取消置顶')).getAttribute('aria-pressed'), 'true');
  await (await menuAction(organize, '取消置顶')).click();
  await (await menuAction(organize, '置顶')).waitFor();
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
  assert.equal(await (await creationProvider(historyPage)).inputValue(), 'personal.codex');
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
  await historyLog.evaluate(element => { element.scrollTop += 200; element.dispatchEvent(new Event('scroll')); });
  await historyPage.waitForFunction(() => {
    const state = JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:fixture-project'));
    return state.reading[state.selectedSessionId]?.anchor < 1102;
  });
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
  const reads = await historyPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-history-reads')));
  assert.equal(reads[0].direction, 'latest');
  assert.ok(reads.length <= 2, 'distant restore must not replay the full transcript');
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
  await historyPage.getByText('正在查看历史消息', { exact: true }).waitFor();
  await pendingInput.waitFor();
  await historyPage.reload();
  await pendingInput.waitFor();
  await historyPage.getByRole('button', { name: '新建对话', exact: true }).click();
  await pendingInput.waitFor({ state: 'detached' });
  await historyPage.locator('.workspace-conversations-list > button').nth(1).click();
  await pendingInput.waitFor();
  await historyPage.evaluate(() => sessionStorage.removeItem('fixture-pending-input'));
  await pendingInput.waitFor({ state: 'detached' });
  await historyPage.getByRole('button', { name: '停止本轮', exact: true }).click();
  await historyPage.getByText('本轮已停止', { exact: true }).waitFor();
  await historyPage.screenshot({ path: resolve(evidence, 'bounded-history-fixture.png') });
  await historyContext.close();
  const settingsContext = await browser.newContext({ viewport: { width: 1200, height: 850 } });
  const settingsPage = await settingsContext.newPage();
  settingsPage.on('pageerror', error => errors.push(error.message));
  settingsPage.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await settingsPage.goto(url);
  await (await creationProvider(settingsPage)).selectOption('personal.codex');
  await settingsPage.getByRole('button', { name: '新建对话' }).click();
  await settingsPage.getByRole('textbox', { name: '消息', exact: true }).fill('设置读取保留草稿');
  assert.equal(await settingsPage.evaluate(() => sessionStorage.getItem('fixture-settings-reads')), null);
  await settingsPage.getByRole('button', { name: '会话设置', exact: true }).click();
  const settingsPanel = settingsPage.getByRole('region', { name: '会话设置', exact: true });
  await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).waitFor();
  await settingsPanel.getByText('default-route · new-default-model · high', { exact: true }).waitFor();
  await settingsPanel.getByText('Codex 报告当前或最近保存的模型配置，不代表每轮实际调用的模型。', { exact: true }).waitFor();
  const settingsGeometry = await settingsPage.evaluate(() => {
    const panel = document.querySelector('.workspace-conversation-settings').getBoundingClientRect();
    const draft = document.querySelector('.workspace-conversation-compose textarea').getBoundingClientRect();
    return { panelBottom: panel.bottom, draftTop: draft.top, draftBottom: draft.bottom, height: innerHeight, overflow: document.documentElement.scrollWidth > innerWidth };
  });
  assert.ok(settingsGeometry.panelBottom < settingsGeometry.draftTop && settingsGeometry.draftBottom < settingsGeometry.height);
  assert.equal(settingsGeometry.overflow, false);
  await settingsPage.screenshot({ path: resolve(evidence, 'native-model-settings-fixture.png') });
  await (await creationProvider(settingsPage)).selectOption('acp.deepseek-harness');
  assert.ok((await settingsPanel.innerText()).includes('existing-codex-model'), 'creation executor must not change current session model');
  await settingsPage.getByRole('combobox', { name: '对话执行器' }).press('Escape');
  await settingsPage.getByRole('button', { name: '会话设置', exact: true }).click();
  await settingsPanel.waitFor({ state: 'detached' });
  assert.equal(await settingsPanel.count(), 0);
  assert.equal(await settingsPage.getByRole('textbox', { name: '消息', exact: true }).inputValue(), '设置读取保留草稿');
  assert.equal(await settingsPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-settings-reads')).length), 1);
  await settingsPage.goto(`${url}?settings-error=1`);
  await settingsPage.getByRole('button', { name: '会话设置', exact: true }).click();
  await settingsPanel.getByRole('status').filter({ hasText: '暂时无法取得模型设置' }).waitFor();
  await settingsPanel.getByRole('button', { name: '刷新设置' }).click();
  await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).waitFor();
  await settingsPage.goto(`${url}?settings-unknown=1`);
  await settingsPage.getByRole('button', { name: '会话设置', exact: true }).click();
  await settingsPanel.getByRole('status').filter({ hasText: '暂时无法取得模型设置' }).waitFor();
  assert.equal(await settingsPanel.getByText('执行器尚未报告', { exact: true }).count(), 2);
  await settingsPage.screenshot({ path: resolve(evidence, 'native-model-settings-unavailable-fixture.png') });
  await settingsPage.goto(`${url}?settings-mismatch=1`);
  await settingsPage.getByRole('button', { name: '会话设置', exact: true }).click();
  await settingsPanel.getByRole('status').filter({ hasText: '暂时无法取得模型设置' }).waitFor();
  assert.equal(await settingsPanel.locator('dd').count(), 0);
  await settingsPage.goto(`${url}?settings-delayed=1`);
  await settingsPage.evaluate(() => sessionStorage.removeItem('fixture-settings-reads'));
  await settingsPage.getByRole('button', { name: '会话设置', exact: true }).click();
  await settingsPanel.getByRole('status').filter({ hasText: '读取执行器设置' }).waitFor();
  await settingsPage.getByRole('button', { name: '新建对话' }).click();
  await settingsPanel.waitFor({ state: 'detached' });
  assert.equal(await settingsPanel.count(), 0);
  await settingsPage.getByRole('button', { name: '会话设置', exact: true }).click();
  await settingsPanel.getByText('existing-route · existing-dsh-model · low', { exact: true }).waitFor();
  await settingsPage.evaluate(() => window.dispatchEvent(new Event('fixture-settle-settings')));
  await settingsPanel.getByText('existing-route · previous-dsh-model', { exact: true }).waitFor();
  assert.equal(await settingsPanel.getByText('existing-route · existing-codex-model · low', { exact: true }).count(), 0);
  const settingsBackend = await settingsPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.equal(settingsBackend.sessions.length, 2);
  assert.equal(settingsBackend.events.length, 0, 'reading settings cannot submit model turns');
  await settingsContext.close();

  const claudeContext = await browser.newContext();
  const claudePage = await claudeContext.newPage();
  claudePage.on('pageerror', error => errors.push(error.message));
  await claudePage.goto(`${url}?settings-unknown=1`);
  await creationProvider(claudePage);
  const claudePicker = claudePage.getByRole('combobox', { name: '对话执行器' });
  await claudePicker.selectOption('personal.claude');
  await claudePage.getByRole('button', { name: '新建对话' }).click();
  await claudePage.getByRole('button', { name: '会话设置', exact: true }).click();
  await claudePage.getByText('Claude Code 默认仅对话。可为本轮选择文件；命令工具未启用。', { exact: true }).waitFor();
  await claudePage.getByRole('button', { name: '会话设置', exact: true }).click();
  await (await attachmentButton(claudePage, '选择只读文件')).click();
  await claudePage.getByText('只读：tests/合成文件.txt', { exact: true }).waitFor();
  await claudePage.getByRole('button', { name: '清除选择' }).click();
  assert.equal(await claudePage.getByText('只读：tests/合成文件.txt', { exact: true }).count(), 0);
  await (await attachmentButton(claudePage, '选择可修改文件')).click();
  await claudePage.getByText('允许读取及修改：tests/合成文件.txt', { exact: true }).waitFor();
  await claudePage.getByRole('button', { name: '会话设置', exact: true }).click();
  await claudePage.getByRole('region', { name: '会话设置' }).getByText('Claude Code', { exact: true }).waitFor();
  await claudePage.getByRole('textbox', { name: '消息', exact: true }).fill('Claude Code 轮次');
  await claudePage.getByRole('button', { name: '发送', exact: true }).click();
  await claudePage.getByRole('button', { name: '停止本轮', exact: true }).click();
  assert.match(await claudePage.evaluate(() => sessionStorage.getItem('fixture-last-file-grant')), /^[\da-f-]{36}$/);
  await claudePage.getByText('本轮已停止', { exact: true }).waitFor();
  await claudePage.reload();
  assert.equal(await (await creationProvider(claudePage)).inputValue(), 'personal.claude');
  await claudePage.getByRole('button', { name: '新建设置', exact: true }).click();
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
  await claudePage.getByRole('status').filter({ hasText: '连接中断，结果未知。' }).waitFor();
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
  await (await creationProvider(imageUnsupportedPage)).selectOption('personal.codex');
  await imageUnsupportedPage.getByRole('button', { name: '新建对话' }).click();
  await imageUnsupportedPage.locator('.workspace-conversation-attachments > summary').click();
  await imageUnsupportedPage.getByText('此 Codex 运行时未报告图片输入能力，当前不能附加图片。', { exact: true }).waitFor();
  assert.equal(await imageUnsupportedPage.getByRole('button', { name: '选择图片' }).count(), 0);
  await imageUnsupportedContext.close();

  const imageCancelContext = await browser.newContext();
  const imageCancelPage = await imageCancelContext.newPage();
  imageCancelPage.on('pageerror', error => errors.push(error.message));
  await imageCancelPage.goto(`${url}?image-cancel=1`);
  await (await creationProvider(imageCancelPage)).selectOption('personal.codex');
  await imageCancelPage.getByRole('button', { name: '新建对话' }).click();
  await (await attachmentButton(imageCancelPage, '选择图片')).click();
  await imageCancelPage.getByText('仅 PNG/JPEG；选择范围限当前工作区。Codex 原生会话可能保留图片历史。', { exact: true }).waitFor();
  assert.equal(await imageCancelPage.getByRole('button', { name: '清除图片' }).count(), 0);
  assert.equal(await imageCancelPage.evaluate(() => sessionStorage.getItem('fixture-last-image-grant')), null);
  await imageCancelContext.close();

  const imageContext = await browser.newContext();
  const imagePage = await imageContext.newPage();
  imagePage.on('pageerror', error => errors.push(error.message));
  await imagePage.goto(url);
  await (await creationProvider(imagePage)).selectOption('personal.codex');
  await imagePage.getByRole('button', { name: '新建对话' }).click();
  await (await attachmentButton(imagePage, '选择图片')).click();
  await imagePage.getByRole('status').filter({ hasText: 'diagram.png' }).waitFor();
  const oldSessionGrant = await imagePage.evaluate(() => sessionStorage.getItem('fixture-last-selected-image-grant'));
  await imagePage.getByRole('button', { name: '新建对话' }).click();
  await imagePage.waitForFunction(id => JSON.parse(sessionStorage.getItem('fixture-released-image-grants') || '[]').includes(id), oldSessionGrant);
  await (await attachmentButton(imagePage, '选择图片')).click();
  await imagePage.getByRole('status').filter({ hasText: 'diagram.png' }).waitFor();
  const clearedGrant = await imagePage.evaluate(() => sessionStorage.getItem('fixture-last-selected-image-grant'));
  await imagePage.getByRole('button', { name: '清除图片' }).click();
  await imagePage.waitForFunction(id => JSON.parse(sessionStorage.getItem('fixture-released-image-grants') || '[]').includes(id), clearedGrant);
  assert.equal(await imagePage.getByRole('status').filter({ hasText: 'diagram.png' }).count(), 0);
  await (await attachmentButton(imagePage, '选择图片')).click();
  await imagePage.getByRole('status').filter({ hasText: 'diagram.png' }).waitFor();
  const sentGrant = await imagePage.evaluate(() => sessionStorage.getItem('fixture-last-selected-image-grant'));
  await imagePage.getByRole('textbox', { name: '消息', exact: true }).fill('分析这张合成图片');
  await imagePage.getByRole('button', { name: '发送', exact: true }).click();
  await imagePage.getByText('包含 1 张图片', { exact: true }).waitFor();
  assert.equal(await imagePage.evaluate(() => sessionStorage.getItem('fixture-last-image-grant')), sentGrant);
  assert.equal(await imagePage.getByRole('button', { name: '清除图片' }).count(), 0);
  const imageBackend = await imagePage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.equal(imageBackend.events.find(event => event.event.event_type === 'message.user').event.payload.image_count, 1);
  assert.equal(JSON.stringify(imageBackend).includes('base64'), false);
  await imageContext.close();

  const imageErrorContext = await browser.newContext();
  const imageErrorPage = await imageErrorContext.newPage();
  imageErrorPage.on('pageerror', error => errors.push(error.message));
  await imageErrorPage.goto(`${url}?image-error=1`);
  await (await creationProvider(imageErrorPage)).selectOption('personal.codex');
  await imageErrorPage.getByRole('button', { name: '新建对话' }).click();
  await (await attachmentButton(imageErrorPage, '选择图片')).click();
  await imageErrorPage.getByText('图片必须位于当前项目工作区内。', { exact: true }).waitFor();
  assert.equal(await imageErrorPage.getByRole('button', { name: '清除图片' }).count(), 0);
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
  await (await menuAction(handoff, '交接到另一对话')).click();
  const handoffDialog = handoff.getByRole('dialog', { name: '交接到另一对话' });
  const target = handoffDialog.getByRole('combobox', { name: '目标对话' });
  const stage = handoffDialog.getByRole('button', { name: '放入目标草稿' });
  await target.waitFor();
  assert.equal(await target.locator('option').count(), 3, 'same project only; foreign and source are not destinations');
  assert.equal(await stage.isDisabled(), true);
  await target.selectOption('managed:handoff-claude');
  await handoffDialog.getByRole('textbox', { name: '新请求' }).fill(nextRequest);
  const portableText = await handoffDialog.locator('pre').textContent();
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
  assert.equal(savedUi.drafts['managed:handoff-claude'], '已有草稿，不能覆盖');
  assert.deepEqual(savedBackend.receipts, {});
  assert.equal(savedBackend.events.every(row => row.session_id === 'managed:handoff-source'), true);
  await handoff.reload();
  await targetDraft.waitFor();
  assert.equal(await targetDraft.inputValue(), portableText);
  await handoff.getByRole('button', { name: '会话设置', exact: true }).click();
  const capabilityEntryGeometry = await handoff.locator('.workspace-conversation-capabilities > summary').evaluate(element => {
    const rect = element.getBoundingClientRect();
    const container = element.closest('.workspace-conversation-settings').getBoundingClientRect();
    return { top: rect.top, bottom: rect.bottom, paneTop: container.top, paneBottom: container.bottom, hit: element.contains(document.elementFromPoint((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2)) };
  });
  assert.ok(capabilityEntryGeometry.top >= capabilityEntryGeometry.paneTop && capabilityEntryGeometry.bottom <= capabilityEntryGeometry.paneBottom && capabilityEntryGeometry.hit, 'capability entry is visible and clickable before scrolling');
  await handoff.getByText('执行器能做什么', { exact: true }).click();
  await handoff.getByRole('listitem').filter({ hasText: '编辑已发内容、分支、文件回滚。' }).waitFor();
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
  assert.equal(await fileReview.locator('.managed-file-review').count(), 0, 'file evidence is not mounted until requested');
  await disclosure.focus();
  await disclosure.press('Enter');
  const resultRegion = fileReview.getByRole('region', { name: 'src/合成.py 的文件变更', exact: true });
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
  const otherSession = fileReview.locator('.workspace-conversations-list > button').filter({ hasText: '其他审阅会话' });
  if (!(await otherSession.isVisible())) await fileReview.getByRole('button', { name: '对话列表', exact: true }).click();
  await otherSession.click();
  const otherDisclosure = fileReview.locator('.managed-tool-result > summary');
  await otherDisclosure.waitFor();
  assert.equal(await fileReview.locator('.managed-file-review').count(), 0, 'review expansion state never crosses sessions with equal sequence numbers');
  await otherDisclosure.click();
  await fileReview.getByText('文件内容未变化。', { exact: true }).waitFor();
  await fileReview.reload();
  assert.equal(await fileReview.locator('.managed-file-review').count(), 0, 'reload defaults to a spacious collapsed transcript');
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
  assert.equal(await nativeEdit.locator('.managed-file-review').count(), 0);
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
  assert.equal(await nativeEdit.locator('.managed-file-review').count(), 0);
  await nativeContext.close();

  const resultsPage = await browser.newPage({ viewport: { width: 1013, height: 675 } });
  resultsPage.on('pageerror', error => errors.push(error.message));
  await resultsPage.addInitScript(() => {
    const sid = 'managed:result-fixture';
    const patchReview = { version: 1, kind: 'native_patch', origin: 'codex',
      changes: [{ path: 'src/合成.cjs', operation: 'update', diff: '@@ -1 +1 @@\n-before\n+after' }], truncated: false };
    const checkReview = { version: 1, kind: 'command_result', origin: 'codex',
      command: 'node --check fixture.cjs', cwd: '.', output: '<img src=x onerror=alert(1)>', exit_code: 7, truncated: false };
    const dshReview = { ...checkReview, origin: 'dsh', exit_code: null, output: '[exit code: 7]' };
    const events = [
      ['message.user', { content: '查看实际修改后的命令结果' }],
      ['tool.started', { label: '文件变更', activity_id: 'patch' }],
      ['tool.completed', { activity_id: 'patch', outcome: 'succeeded', review: patchReview }],
      ['tool.completed', { activity_id: 'failed-check', outcome: 'failed', review: checkReview }],
      ['tool.completed', { activity_id: 'unknown-check', outcome: 'succeeded', review: dshReview }],
    ].map(([event_type, payload], index) => ({ session_id: sid, sequence: index + 1, observed_at: '1',
      event: { provider_event_id: String(index), turn_id: 'result-turn', event_type, payload } }));
    localStorage.setItem('managed-conversation-browser-backend', JSON.stringify({ events, receipts: {}, interrupted: [],
      sessions: [{ session_id: sid, runtime_provider: 'personal.codex', project_id: 'fixture-project', workspace_ref: 'C:/fixture/项目目录', provider_session_id: 'fixture' }] }));
    localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: sid, drafts: {}, reading: {} }));
  });
  await resultsPage.goto(url);
  const results = resultsPage.locator('.managed-tool-result > summary');
  await results.first().waitFor();
  assert.equal(await results.count(), 3);
  assert.equal(await resultsPage.locator('.managed-file-review').count(), 0);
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
  await results.filter({ hasText: '退出码未知' }).click();
  await commandRegion.getByText('退出码未知', { exact: true }).waitFor();
  assert.equal(await commandRegion.locator('pre').last().textContent(), '[exit code: 7]');
  await resultsPage.close();

  const composer = await browser.newPage({ viewport: { width: 1376, height: 862 } });
  composer.on('pageerror', error => errors.push(error.message));
  await composer.goto(`${url}?workspace-entry=1`);
  await composer.getByRole('button', { name: '对话', exact: true }).click();
  await (await creationProvider(composer)).selectOption('personal.claude');
  await composer.getByRole('button', { name: '新建对话' }).click();
  await composer.getByRole('textbox', { name: '消息', exact: true }).waitFor();
  const defaultChat = await readingArea(composer);
  assert.equal(await composer.locator('.workspace-registry-project-layout').count(), 0, 'chat is a main surface rather than a project detail');
  assert.ok(defaultChat.log.height >= 400 && defaultChat.log.width >= 780, 'the desktop reading area has useful space');
  assert.equal(defaultChat.main.paddingLeft, '0px');
  await composer.getByRole('button', { name: '对话列表', exact: true }).click();
  const focusedChat = await readingArea(composer);
  assert.ok(focusedChat.log.width > defaultChat.log.width + 180 && focusedChat.log.height === defaultChat.log.height, 'collapsing the list returns space to the transcript');
  await composer.screenshot({ path: resolve(evidence, 'full-workspace-conversation.png') });
  const actions = composer.locator('.workspace-conversation-menu > summary');
  await actions.focus();
  await actions.press('Enter');
  await composer.getByRole('button', { name: '归档', exact: true }).waitFor();
  await actions.press('Escape');
  assert.equal(await composer.getByRole('button', { name: '归档', exact: true }).count(), 0);
  assert.equal(await actions.evaluate(element => document.activeElement === element), true);
  const defaultInput = composer.getByRole('textbox', { name: '消息', exact: true });
  await defaultInput.fill('往返工作区仍保留的草稿');
  await composer.getByRole('button', { name: '返回工作区', exact: true }).click();
  assert.equal(await composer.getByRole('button', { name: '对话', exact: true }).evaluate(element => document.activeElement === element), true);
  await composer.getByRole('button', { name: '对话', exact: true }).click();
  assert.equal(await defaultInput.inputValue(), '往返工作区仍保留的草稿');
  await composer.setViewportSize({ width: 1013, height: 675 });
  await composer.waitForFunction(() => document.querySelector('.workspace-conversations-body')?.classList.contains('is-single-pane'));
  const minimumChat = await readingArea(composer);
  for (const layout of [defaultChat, focusedChat, minimumChat]) {
    assert.ok(Math.abs(layout.transcript.left - layout.card.left) <= 1 && Math.abs(layout.transcript.right - layout.card.right) <= 1);
  }
  writeFileSync(resolve(evidence, 'reading-area.json'), JSON.stringify({ defaultChat, focusedChat, minimumChat }, null, 2));
  await composer.screenshot({ path: resolve(evidence, 'minimum-default-conversation.png') });
  assert.ok(minimumChat.log.width > 800 && minimumChat.log.height >= 280 && !minimumChat.overflow, 'the minimum window gives the transcript the full content width');
  await composer.getByRole('button', { name: '对话列表', exact: true }).click();
  assert.equal(await defaultInput.isVisible(), false, 'compact mode shows one pane at a time');
  await composer.locator('.workspace-conversations-list > button').first().click();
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
  await composer.getByRole('button', { name: '会话设置', exact: true }).click();
  await composer.getByRole('region', { name: '会话设置' }).waitFor();
  await composer.setViewportSize({ width: 1013, height: 675 });
  const minimumBefore = await composerBounds(composerSend);
  await composerInput.focus();
  await composerInput.press('Tab');
  const minimumAfter = await composerBounds(composerSend);
  await composer.screenshot({ path: resolve(evidence, 'minimum-workspace-composer.png') });
  const narrow = await browser.newPage({ viewport: { width: 320, height: 640 } });
  narrow.on('pageerror', error => errors.push(error.message));
  await narrow.goto(url);
  await (await creationProvider(narrow)).selectOption('personal.codex');
  await narrow.getByRole('button', { name: '新建对话' }).click();
  await (await attachmentButton(narrow, '选择图片')).click();
  const narrowInput = narrow.getByRole('textbox', { name: '消息', exact: true });
  await narrowInput.fill('窄窗口');
  await narrowInput.press('Tab');
  const narrowComposer = await composerBounds(narrow.getByRole('button', { name: '发送', exact: true }));
  const composerGeometry = { desktopComposer, minimumBefore, minimumAfter, narrowComposer };
  writeFileSync(resolve(evidence, 'composer-geometry.json'), JSON.stringify({ ...composerGeometry, defaultChat, focusedChat, minimumChat }, null, 2));
  assert.ok(desktopComposer.inside && desktopComposer.hit, 'the workspace composer fits at the desktop default');
  assert.ok(minimumBefore.inside && minimumBefore.hit, 'the minimum workspace window keeps send visible even with settings open');
  assert.ok(minimumAfter.inside && minimumAfter.hit && await composerSend.evaluate(el => el === document.activeElement), 'the minimum window exposes the focused send action');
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
  await (await creationProvider(accessPage)).selectOption('personal.codex');
  const accessSelect = accessPage.getByRole('combobox', { name: 'Codex 工具权限', exact: true });
  assert.equal(await accessSelect.inputValue(), 'text_suggestions');
  await accessSelect.selectOption('workspace_tools_unelevated');
  await accessPage.getByText(/Windows 兼容沙箱隔离较少/).waitFor();
  assert.equal(await accessPage.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  await accessPage.screenshot({ path: resolve(evidence, 'codex-access-create-compact.png') });
  await accessPage.getByRole('button', { name: '新建对话', exact: true }).click();
  const accessInput = accessPage.getByRole('textbox', { name: '消息', exact: true });
  await accessPage.locator('.workspace-conversation-compose-meta').getByText('Codex · 工作区执行 · Windows 兼容沙箱', { exact: true }).waitFor();
  assert.equal(await accessPage.getByText(/此会话提供文字建议/).count(), 0);
  await accessInput.fill('权限选择后保留中文草稿');
  assert.equal(await accessPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')).execution_access), 'workspace_tools_unelevated');
  await accessPage.getByRole('button', { name: '会话设置', exact: true }).click();
  await accessPage.getByRole('region', { name: '会话设置', exact: true }).getByText('工作区执行 · Windows 兼容沙箱', { exact: true }).waitFor();
  const accessPanel = accessPage.getByRole('region', { name: '会话设置', exact: true });
  await accessPanel.locator('summary').click();
  assert.match(await accessPanel.innerText(), /允许读取及修改当前工作区、执行原生命令/);
  assert.match(await accessPanel.innerText(), /隔离较少/);
  const accessGeometry = await composerBounds(accessPage.getByRole('button', { name: '发送', exact: true }));
  assert.ok(accessGeometry.inside && accessGeometry.hit, 'tool permission details keep the compact composer operable');
  await accessPage.reload();
  assert.equal(await accessInput.inputValue(), '权限选择后保留中文草稿');
  await accessPage.locator('.workspace-conversation-compose-meta').getByText('Codex · 工作区执行 · Windows 兼容沙箱', { exact: true }).waitFor();
  await accessPage.getByRole('button', { name: '会话设置', exact: true }).click();
  await accessPage.getByRole('region', { name: '会话设置', exact: true }).getByText('工作区执行 · Windows 兼容沙箱', { exact: true }).waitFor();
  await creationProvider(accessPage);
  assert.equal(await accessSelect.inputValue(), 'text_suggestions', 'tool grants never become a remembered creation default');
  await accessSelect.selectOption('workspace_tools');
  await (await creationProvider(accessPage)).selectOption('acp.deepseek-harness');
  assert.equal(await accessSelect.count(), 0, 'Codex access controls do not appear for other providers');
  await accessPage.getByRole('button', { name: '新建对话', exact: true }).click();
  await accessPage.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')).runtime_provider === 'acp.deepseek-harness');
  assert.equal(await accessPage.evaluate(() => Object.hasOwn(JSON.parse(sessionStorage.getItem('fixture-last-create-input')), 'execution_access')), false);
  await accessContext.close();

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
  await stopPage.goto(url);
  await stopPage.getByText('本轮生成已停止；已启动的命令可能继续运行。', { exact: true }).waitFor();
  await stopPage.getByRole('button', { name: '会话设置', exact: true }).click();
  await stopPage.getByRole('region', { name: '会话设置', exact: true }).locator('summary').click();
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
  await stopPage.getByText('本轮生成已停止；已启动的命令可能继续运行。', { exact: true }).waitFor();
  const finalStop = await stopPage.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
  assert.deepEqual(finalStop.interrupted, ['new-turn'], 'late old command never changes the stopped turn');
  await stopContext.close();

  const unifiedContext = await browser.newContext({ viewport: { width: 1376, height: 862 } });
  const unified = await unifiedContext.newPage();
  unified.on('pageerror', error => errors.push(error.message));
  await unified.goto(url + '?unified-entry=1&target=project');
  await unified.getByRole('button', { name: '新建对话', exact: true }).waitFor();
  assert.equal(await (await creationProvider(unified)).inputValue(), 'personal.codex');
  assert.deepEqual(await unified.getByRole('combobox', { name: '对话执行器' }).locator('option').evaluateAll(options => options.map(option => option.value)), ['personal.codex', 'personal.claude', 'acp.deepseek-harness']);
  await unified.getByRole('button', { name: '新建对话', exact: true }).click();
  const unifiedDraft = unified.getByRole('textbox', { name: '消息', exact: true });
  await unifiedDraft.fill('保留根目录的草稿');
  const rootCreated = await unified.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
  assert.equal(rootCreated.workspace_root, 'C:/fixture/项目目录');
  await unified.getByRole('button', { name: '打开指定子目录', exact: true }).click();
  await unified.getByRole('heading', { name: '开始一个新对话', exact: true }).waitFor();
  assert.equal(await unifiedDraft.count(), 0, 'an explicit new directory never opens a remembered session from a different root');
  await unified.getByRole('button', { name: '新建对话', exact: true }).click();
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
  assert.equal(await unified.getByRole('combobox', { name: '项目', exact: true }).inputValue(), 'fixture-project');
  await unified.goto(url + '?unified-entry=1&target=missing');
  await unified.getByRole('heading', { name: '此目录尚未关联到项目' }).waitFor();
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
  await unified.getByText('保留下来的内置会话历史。', { exact: true }).waitFor();
  await unified.getByText('旧版内置会话已退役。可查看历史；请用其他执行器新建对话。', { exact: true }).waitFor();
  assert.equal(await unifiedDraft.isDisabled(), true);
  assert.equal(await unified.getByRole('button', { name: '发送', exact: true }).isDisabled(), true);
  assert.equal(await (await creationProvider(unified)).inputValue(), 'personal.codex', 'a retired saved default falls back to Codex');
  await unified.getByRole('button', { name: '新建设置', exact: true }).click();
  await (await menuAction(unified, '交接到另一对话')).click();
  await unified.getByText('没有可接收交接的对话。请先在同一项目新建或恢复一个对话。', { exact: true }).waitFor();
  await unified.screenshot({ path: resolve(evidence, 'retired-history-read-only.png') });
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
  const cases = ['empty', 'create', 'two-turns', 'exact-stop', 'per-session-draft-switch', 'selected-session-reload', 'long-transcript-reading-position-reload', 'uncertain-reload-reconcile-no-resend', 'definite-rejection-keeps-draft-without-retry', 'live-tool-start-and-correlated-failure', 'markdown-and-clipboard', 'controlled-links-and-no-remote-fetch', 'ai-entry-shared-state-and-registry-retry', 'live-markdown-preview-replaced-by-durable-item-before-turn-end'];
  cases.push('running-draft-enter-inserts-line-without-queueing');
  cases.push('rename-and-reset-automatic-title', 'unicode-title-search-and-no-matches', 'pin-order-persists-after-reload', 'archive-restore-keeps-native-binding-and-draft', 'organization-error-keeps-state-and-allows-retry');
  cases.push('1201-event-recent-page-is-bounded', 'backfill-anchor-stability-and-200-event-cap', 'distant-anchor-reload-with-two-bounded-reads', 'active-turn-control-outside-history-window', 'return-to-latest-includes-concurrent-arrival', 'creation-default-persists-without-changing-current-executor');
  cases.push('settings-only-read-on-open', 'current-model-is-distinct-from-new-default', 'creation-executor-does-not-change-current-model', 'settings-error-and-explicit-retry', 'unknown-model-is-not-invented', 'settings-rejects-mismatched-session', 'late-model-settings-do-not-cross-sessions', 'settings-retains-input-space-and-draft');
  cases.push('pending-human-input-independent-of-history-and-reload', 'pending-human-input-clears-on-session-switch-and-withdrawal');
  cases.push('uncertain-send-isolated-and-two-receipts-reconciled-independently', 'uncertain-create-keeps-existing-composer-available');
  cases.push('claude-provider-identity-turn-scoped-stop-and-restore', 'claude-auth-failure-remains-retryable');
  cases.push('native-loss-remains-unknown-and-allows-explicit-new-draft-without-replay');
  cases.push('claude-file-selection-for-one-send-only', 'claude-file-selection-error-is-visible');
  cases.push('codex-image-unsupported-capability-explained', 'codex-image-dialog-cancel-keeps-composer-clean', 'codex-image-grant-is-revoked-on-session-switch-and-clear', 'codex-image-sent-once-and-only-count-is-persisted', 'codex-image-outside-workspace-error-is-visible');
  cases.push('workspace-default-composer-action-fits', 'minimum-workspace-composer-remains-keyboard-and-pointer-operable', 'narrow-composer-action-fits');
  cases.push('project-chat-uses-main-surface', 'collapse-list-returns-reading-width', 'minimum-window-single-pane-and-draft-preservation', 'return-to-workspace-restores-draft-and-navigation-focus', 'conversation-menu-keyboard-escape-restores-focus');
  cases.push('handoff-filters-foreign-sessions-and-keeps-bounded-durable-text', 'handoff-preserves-existing-draft', 'handoff-stages-without-send-and-restores-target-draft');
  cases.push('handoff-refuses-pending-human-input-and-uncertain-delivery', 'handoff-preview-fits-compact-window', 'executor-capabilities-are-on-demand');
  cases.push('capability-entry-is-visible-in-compact-settings-before-scrolling');
  cases.push('host-file-evidence-is-optional-and-verified-before-render', 'file-diff-is-on-demand-keyboard-operable-and-copyable',
    'diff-content-is-literal-and-does-not-execute-html', 'expanded-diff-fits-compact-transcript-and-keeps-composer-operable', 'review-expansion-does-not-cross-sessions-and-unchanged-file-is-explicit');
  cases.push('native-edit-result-is-paired-success-only-and-literal', 'native-fragments-claim-neither-file-hash-nor-check', 'native-review-keyboard-toggle-and-compact-composer-remain-operable');
  cases.push('codex-tools-require-explicit-creation-choice-and-report-sandbox', 'codex-tool-permission-survives-reload-without-becoming-creation-default', 'codex-access-does-not-leak-to-other-providers-and-compact-composer-stays-operable');
  cases.push('codex-native-diff-and-failed-command-are-reviewable', 'dsh-output-does-not-imply-exit-status', 'native-command-review-preserves-compact-composer');
  cases.push('codex-stop-discloses-command-boundary', 'late-command-result-stays-with-canceled-turn', 'new-turn-stop-ignores-late-previous-command');
  cases.push('conversation-layout-matrix-360-768-1013-1024-1376-1440', 'reply-copy-includes-complete-markdown', 'new-dialog-defaults-to-codex-and-excludes-retired-provider', 'unified-project-and-extension-deep-links-honor-requested-directory', 'explicit-child-directory-does-not-open-remembered-other-root', 'unregistered-directory-does-not-create-a-fake-workspace', 'retired-history-is-readable-and-cannot-send-or-reconnect', 'retired-provider-cannot-receive-handoff', 'unified-entry-never-starts-retired-transport-or-iframe', 'auto-growing-draft-is-bounded', 'transcript-and-composer-share-exact-edges');
  cases.push('harness-idle-after-settled-turn-hides-reconnect', 'harness-interrupted-turn-preserves-recovery');
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', cases, geometry, settingsGeometry, capabilityEntryGeometry, reviewGeometry, reviewComposer, nativeGeometry, nativeComposer, restoredTop, errors }, null, 2));
  console.log(`managed conversation browser fixture: ${cases.length} scenarios passed`);
} finally { await browser.close(); await server.close(); }
