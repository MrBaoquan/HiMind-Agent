import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const runtime = createRuntime('conversation-flow', { shortTemporary: true });
const inputs = ['src/pages/WorkspaceConversationPanel.tsx', 'src/pages/WorkspaceConversationPanel.css',
  'src/pages/managedConversationUiState.ts',
  'src/pages/ConversationModelMenu.tsx', 'src/pages/ConversationProjectList.tsx', 'src/services/managedSessions.ts',
  'scripts/fixtures/workspace-conversation.tsx', 'scripts/check-conversation-flow.browser.mjs'];
const hashes = () => Object.fromEntries(inputs.map(path => [path, createHash('sha256').update(readFileSync(resolve(root, path))).digest('hex')]));
const source = hashes();
const server = await createServer({ root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false } });
await server.listen();
const browser = await chromium.launch({ channel: 'msedge' });
const context = await browser.newContext({ viewport: { width: 1280, height: 820 }, reducedMotion: 'reduce' });
const page = await context.newPage();
page.setDefaultTimeout(15000);
const errors = [];
const checks = [];
const geometry = {};
const timings = {};
page.on('pageerror', error => errors.push(error.message));
const button = name => page.getByRole('button', { name, exact: true });
const sidebar = page.locator('#shell-sidebar');
const message = page.getByRole('textbox', { name: '消息', exact: true });
const log = page.getByRole('log', { name: '对话消息', exact: true });
const latest = button('返回最新消息');
const modelTrigger = page.locator('summary[data-executor]');
const executorTrigger = modelTrigger;
const executorOptions = page.getByRole('group', { name: '执行器', exact: true });
const send = button('发送');
const emit = name => page.evaluate(name => window.dispatchEvent(new Event('fixture-flow-' + name)), name);
const readCount = name => page.evaluate(name => Number(sessionStorage.getItem('fixture-flow-' + name) || 0), name);
const waitForCount = (name, count) => page.waitForFunction(([name, count]) =>
  Number(sessionStorage.getItem('fixture-flow-' + name) || 0) >= count, [name, count]);
const shot = name => page.screenshot({ path: resolve(runtime.directory, name + '.png'), animations: 'disabled' });
const scrollFacts = () => log.evaluate(node => ({ top: node.scrollTop, height: node.clientHeight, end: node.scrollHeight }));
const assertAtEnd = async () => {
  await page.waitForFunction(() => {
    const node = document.querySelector('.workspace-conversation-messages');
    return node && node.clientHeight && node.scrollHeight - node.scrollTop - node.clientHeight < 4;
  });
  await latest.waitFor({ state: 'hidden' });
};
const noTransportCopy = async () => {
  assert.equal(await page.getByText(/发送消息…|消息已加入待处理队列|新对话创建结果待核对|有一项投递待核对/).count(), 0);
};

try {
  const fixture = 'http://127.0.0.1:' + server.httpServer.address().port
    + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&reading-polish&live-preview&conversation-flow';
  await page.goto(fixture, { timeout: 120000, waitUntil: 'domcontentloaded' });
  await log.locator('[data-sequence]').first().waitFor();
  await assertAtEnd();

  await modelTrigger.click();
  await page.getByText('读取模型…', { exact: true }).waitFor();
  await emit('release-models');
  await button('GPT-5.6 Terra').click();
  assert.match(await modelTrigger.innerText(), /GPT-5.6 Terra/);
  await modelTrigger.click();
  await button('GPT-5.6 Terra').waitFor();
  assert.equal(await page.getByText('读取模型…', { exact: true }).count(), 0);
  assert.equal(await readCount('models'), 1);
  await emit('directory');
  await waitForCount('models', 2);
  await button('GPT-5.6 Terra').waitFor();
  await emit('release-models');
  await modelTrigger.press('Escape');
  await modelTrigger.click();
  await waitForCount('models', 3);
  assert.equal(await page.getByText('读取模型…', { exact: true }).count(), 0);
  await shot('cached-catalog');
  await emit('release-models');
  await modelTrigger.press('Escape');
  checks.push('model selection immediately updates label; reopen reuses one RPC; invalidation and refresh failure retain current options');

  await log.hover();
  await page.mouse.wheel(0, -440);
  await latest.waitFor();
  const reading = await scrollFacts();
  const other = sidebar.locator('[data-session-row="managed:workspace-preview-followup"]').first();
  await other.click();
  await log.locator('[data-sequence]').first().waitFor();
  await latest.waitFor({ state: 'hidden' });
  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await latest.waitFor();
  assert.ok(Math.abs((await scrollFacts()).top - reading.top) < 6, 'reading position restored for original conversation');
  await message.fill('回执先到的流畅性检查');
  await send.click();
  await log.getByText('回执先到的流畅性检查', { exact: true }).waitFor();
  await log.getByText('生成中', { exact: true }).waitFor();
  await noTransportCopy();
  await assertAtEnd();
  await emit('start-1');
  await emit('complete-1');
  await log.getByText('短回复 1。', { exact: true }).waitFor();
  await assertAtEnd();
  assert.equal(await log.getByText('回执先到的流畅性检查', { exact: true }).count(), 1);
  geometry.receiptFirst = await scrollFacts();
  checks.push('switches restore each reading position; send resumes following; receipt-first short reply renders at the bottom');

  await sidebar.getByRole('button', { name: '新对话', exact: true }).click();
  await message.fill('先创建再发送的首条消息');
  await send.click();
  await log.getByText('先创建再发送的首条消息', { exact: true }).waitFor();
  await noTransportCopy();
  await message.fill('创建尚未回执时写的下一条');
  await message.evaluate(node => node.form.requestSubmit());
  assert.equal(await readCount('create'), 1);
  await emit('release-create');
  await waitForCount('send', 2);
  await waitForCount('status', 1);
  await page.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]')?.value === '创建尚未回执时写的下一条');
  await message.fill('发送尚未回执时写的下一条');
  await executorTrigger.click();
  await executorOptions.getByText(/正在读取执行器状态|当前轮次结束后可切换执行器/).waitFor();
  await shot('executor-status-pending');
  await log.locator('article[data-sequence]').getByText('先创建再发送的首条消息', { exact: true }).waitFor();
  assert.equal(await log.getByText('先创建再发送的首条消息', { exact: true }).count(), 1);
  await noTransportCopy();
  if (!await executorOptions.isVisible()) await executorTrigger.click();
  await executorOptions.getByText('当前轮次结束后可切换执行器。', { exact: true }).waitFor();
  await emit('release-send');
  await emit('release-status');
  await emit('complete-2');
  await log.getByText('短回复 2。', { exact: true }).waitFor();
  assert.equal(await message.inputValue(), '发送尚未回执时写的下一条');
  await assertAtEnd();
  if (!await executorOptions.isVisible()) await executorTrigger.click();
  await executorOptions.getByRole('button', { name: 'OpenCode', exact: true }).click();
  await executorOptions.getByRole('alert').getByText(/OpenCode 配置不可用/).waitFor();
  await shot('executor-target-unavailable');
  assert.equal(await readCount('send'), 2);
  geometry.eventsFirst = await scrollFacts();
  checks.push('first-send bubble appears immediately; creation and send receipts preserve newer drafts; duplicate submit is rejected; executor remains operable');

  await sidebar.getByRole('button', { name: '新对话', exact: true }).click();
  await page.evaluate(() => sessionStorage.setItem('fixture-flow-create-uncertain', '1'));
  await message.fill('必须保留的首条草稿');
  await send.click();
  await waitForCount('create', 2);
  await emit('release-create');
  await button('核对创建').waitFor();
  assert.equal(await message.inputValue(), '');
  assert.equal(await send.isDisabled(), true);
  await button('核对创建').click();
  await button('结束等待').waitFor();
  await message.fill('核对后更新的草稿');
  await shot('uncertain-create');
  await button('结束等待').click();
  await button('核对创建').waitFor({ state: 'detached' });
  assert.equal(await message.inputValue(), '核对后更新的草稿');
  await button('取回原消息').click();
  assert.equal(await message.inputValue(), '核对后更新的草稿\n\n必须保留的首条草稿');
  assert.equal(await send.isEnabled(), true);
  assert.equal(await readCount('create'), 2);
  assert.equal(await readCount('send'), 2);
  checks.push('uncertain creation can stop waiting after checking the original receipt and preserves edits without resubmitting');

  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await log.getByText('短回复 1。', { exact: true }).waitFor();
  await page.evaluate(() => sessionStorage.setItem('fixture-flow-send-disconnect', '1'));
  await message.evaluate(node => {
    node.addEventListener('input', () => {
      performance.mark('flow-input');
      requestAnimationFrame(() => {
        if (node.value === '短断线时已受理的消息') performance.mark('flow-local-input');
      });
    }, { once: true });
    node.form.addEventListener('submit', () => performance.mark('flow-submit'), { once: true });
    const log = document.querySelector('[role="log"]');
    const observer = new MutationObserver(() => {
      if (log.textContent.includes('短断线时已受理的消息') && !performance.getEntriesByName('flow-local-bubble').length) {
        performance.mark('flow-local-bubble');
      }
      if (log.textContent.includes('短回复 3。')) {
        performance.mark('flow-rendered');
        observer.disconnect();
      }
    });
    observer.observe(log, { childList: true, subtree: true, characterData: true });
  });
  await message.fill('短断线时已受理的消息');
  await send.click();
  await button('核对投递').waitFor();
  assert.equal(await log.getByText('短回复 1。', { exact: true }).isVisible(), true);
  await message.fill('短断线期间写的下一条');
  assert.equal(await send.isDisabled(), true);
  await emit('reconnect');
  await waitForCount('readback', 1);
  await button('核对投递').waitFor({ state: 'hidden' });
  await emit('complete-3');
  await log.getByText('短回复 3。', { exact: true }).waitFor();
  assert.equal(await readCount('send'), 3);
  assert.equal(await readCount('reconcile'), 0);
  assert.equal(await log.getByText('短断线时已受理的消息', { exact: true }).count(), 1);
  assert.equal(await message.inputValue(), '短断线期间写的下一条');
  timings.disconnectedSend = await page.evaluate(() => {
    const at = name => performance.getEntriesByName(name)[0]?.startTime;
    return {
      inputToObservedMs: at('flow-local-input') - at('flow-input'),
      submitToBubbleMs: at('flow-local-bubble') - at('flow-submit'),
      submitToFixtureHostMs: at('fixture-flow:received-3') - at('flow-submit'),
      hostToFixtureTurnEventMs: at('fixture-flow:started-3') - at('fixture-flow:received-3'),
      fixtureReplyToRenderedMs: at('flow-rendered') - at('fixture-flow:reply-3'),
    };
  });
  assert.ok(Object.values(timings.disconnectedSend).every(value => Number.isFinite(value) && value >= 0));
  await shot('recovered-with-next-draft');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await log.getByText('短回复 3。', { exact: true }).waitFor();
  assert.equal(await message.inputValue(), '短断线期间写的下一条');
  assert.equal(await readCount('send'), 3);
  checks.push('short outage keeps the last transcript, reads the original request without invoking reconciliation or sending again, and preserves the later draft after reload');

  const secondWindow = await context.newPage();
  await secondWindow.goto(fixture, { waitUntil: 'domcontentloaded' });
  await secondWindow.locator('#shell-sidebar [data-session-row="managed:workspace-preview-followup"]').first().click();
  const secondDraft = secondWindow.getByRole('textbox', { name: '消息', exact: true });
  await secondDraft.fill('另一窗口中的其他会话草稿');
  await secondDraft.blur();
  assert.equal(await message.inputValue(), '短断线期间写的下一条');
  await sidebar.locator('[data-session-row="managed:workspace-preview-followup"]').first().click();
  await page.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]')?.value === '另一窗口中的其他会话草稿');
  await message.evaluate(node => {
    const nativeValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
    nativeValue.call(node, '当前窗口的并发编辑');
    node.dispatchEvent(new Event('input', { bubbles: true }));
    // Simulates the other window's write landing before its storage event.
    localStorage.setItem('workspace-conversation-draft.v2:fixture-project:drafts:managed%3Aworkspace-preview-followup', '另一窗口的并发编辑');
  });
  await page.getByText('另一窗口的草稿已保留', { exact: true }).waitFor();
  assert.equal(await message.inputValue(), '另一窗口的并发编辑');
  await page.getByRole('button', { name: '追加到当前草稿', exact: true }).click();
  assert.equal(await message.inputValue(), '另一窗口的并发编辑\n\n当前窗口的并发编辑');
  await secondWindow.close();
  checks.push('draft updates in another window remain scoped to the original conversation');

  const activeDraftKey = 'workspace-conversation-draft.v2:fixture-project:drafts:managed%3Aworkspace-preview-followup';
  await page.clock.install();
  await page.clock.pauseAt(new Date(Date.now() + 5000));
  await message.fill('正在输入第一段');
  await page.clock.runFor(70);
  await message.fill('正在输入第一段，又写了第二段');
  await page.clock.runFor(70);
  assert.equal(await page.evaluate(key => localStorage.getItem(key), activeDraftKey), '正在输入第一段，又写了第二段');
  const longDraft = '第三段为未发送的长草稿。'.repeat(800);
  await message.fill(longDraft);
  await message.blur();
  assert.equal(await page.evaluate(key => localStorage.getItem(key), activeDraftKey), longDraft);
  await page.reload({ waitUntil: 'domcontentloaded' });
  await sidebar.locator('[data-session-row="managed:workspace-preview-followup"]').first().click();
  await page.waitForFunction(text => document.querySelector('textarea[aria-label="消息"]')?.value === text, longDraft);
  assert.equal(await readCount('send'), 3);
  checks.push('continuous typing checkpoints draft text and a long paste survives reload without being sent');

  assert.deepEqual(errors, []);
  assert.deepEqual(hashes(), source);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ checks, geometry, timings, source }, null, 2));
  console.log(JSON.stringify({ groups: checks.length, evidence: runtime.directory }));
} catch (error) {
  await shot('failure').catch(() => {});
  writeFileSync(resolve(runtime.directory, 'failure.json'), JSON.stringify({ error: String(error), checks, geometry, timings, errors }, null, 2));
  throw error;
} finally {
  await browser.close();
  await server.close();
}
