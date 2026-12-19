import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('send-recovery', { shortTemporary: true });
const server = await createServer({
  root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const browser = await chromium.launch({ channel: 'msedge' });
const url = 'http://127.0.0.1:' + server.httpServer.address().port + '/scripts/fixtures/conversation-entry.html';
const errors = [];
const checks = [];
const button = (page, name) => page.getByRole('button', { name, exact: true });
const textbox = page => page.getByRole('textbox', { name: '消息', exact: true });
const transcript = page => page.getByRole('log', { name: '对话消息' });
const failedMessage = page => transcript(page).locator('article.user').filter({ hasText: '等待恢复的消息' });
const inbox = page => page.getByRole('region', { name: '待处理消息' });
const ledger = page => page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
let page;

async function open(scenario, width = 1280) {
  page = await browser.newPage({ viewport: { width, height: 820 }, reducedMotion: 'reduce' });
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(url + '?shell-entry&workspace-preview&queue&send-recovery=' + scenario,
    { timeout: 120000, waitUntil: 'domcontentloaded' });
  await failedMessage(page).waitFor();
}

async function chooseModel(name) {
  await page.locator('.conversation-composer-model-menu summary').click();
  await button(page, name).click();
}

async function send(content) {
  await textbox(page).fill(content);
  await button(page, '发送').click();
}

try {
  await open('failed');
  await failedMessage(page).getByText(/Codex 无法继续此会话/).waitFor();
  assert.equal(await inbox(page).count(), 0);
  assert.equal(await button(page, '继续队列').count(), 0);
  await textbox(page).fill('已有草稿');
  assert.equal(await failedMessage(page).getByRole('button', { name: '重试', exact: true }).isEnabled(), true);
  await failedMessage(page).locator('summary[aria-label="更多失败消息操作"]').click();
  await failedMessage(page).getByRole('button', { name: '编辑消息', exact: true }).click();
  await button(page, '追加到草稿').click();
  assert.equal(await textbox(page).inputValue(), '已有草稿\n\n等待恢复的消息');
  await textbox(page).fill('');
  await chooseModel('GPT-6 Luna');
  await send('本轮模型会失败');
  await page.getByText(/gpt-6-luna.*HTTP 404/).waitFor();
  await transcript(page).locator('article.user').filter({ hasText: '本轮模型会失败' }).getByText(/触发|HTTP 404/).waitFor();
  await page.screenshot({ path: resolve(runtime.directory, 'model-404.png') });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.getByText(/gpt-6-luna.*HTTP 404/).waitFor();
  await chooseModel('GPT-6.2 Sol');
  await textbox(page).fill('重试前写下的新草稿');
  await failedMessage(page).getByRole('button', { name: '重试', exact: true }).click();
  await page.getByText('原对话已继续。', { exact: true }).waitFor();
  const result = await ledger(page);
  const attempts = result.inbox.filter(item => item.request_id !== 'previous-request');
  assert.deepEqual(attempts.map(item => item.model_id), ['gpt-6-luna', 'gpt-6.2-sol']);
  assert.equal(new Set(attempts.map(item => item.request_id)).size, 2);
  assert.equal(new Set(attempts.map(item => item.session_id)).size, 1);
  assert.equal(await textbox(page).inputValue(), '重试前写下的新草稿');
  assert.equal(await transcript(page).getByText(/Codex 无法继续此会话/).count(), 0);
  checks.push('model 404, reload, same conversation with current model, draft append and dismiss');
  await page.close();

  await open('fifo');
  await textbox(page).fill('暂停期间的新消息');
  await button(page, '加入队尾').click();
  await inbox(page).getByText('暂停期间的新消息', { exact: true }).waitFor();
  assert.deepEqual((await ledger(page)).inbox.map(item => item.state), ['failed', 'queued', 'queued']);
  await button(page, '继续队列').click();
  await page.getByRole('log', { name: '对话消息' }).getByText('更早排队的消息', { exact: true }).waitFor();
  assert.deepEqual((await ledger(page)).inbox.map(item => item.state), ['failed', 'completed', 'queued']);
  checks.push('new input preserves paused FIFO and explicit resume starts the oldest item');
  await page.close();

  await open('unknown', 390);
  await page.getByText('消息可能已发送', { exact: true }).waitFor();
  assert.equal(await button(page, '更多发送操作').count(), 1);
  await failedMessage(page).getByRole('button', { name: '复制消息', exact: true }).waitFor();
  assert.equal(await inbox(page).count(), 0);
  assert.equal(await button(page, '核对发送状态').count(), 1);
  await page.screenshot({ path: resolve(runtime.directory, 'unknown-collapsed-narrow.png') });
  assert.equal(await button(page, '继续队列').count(), 0);
  assert.equal(await button(page, '重试').count(), 0);
  assert.equal(await button(page, '移除失败消息').count(), 0);
  await button(page, '更多发送操作').click();
  assert.equal(await inbox(page).count(), 0);
  await button(page, '核对发送状态').click();
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-request-reads')).filter(call => call.reconcile)),
    [{ id: 'previous-request', reconcile: true }]);
  assert.equal((await ledger(page)).inbox[0].state, 'delivery_unknown');
  await textbox(page).fill('隔离的后续草稿');
  assert.equal(await button(page, '发送').isDisabled(), true);
  await button(page, '移到已删除').click();
  await button(page, '确认移到已删除').click();
  await page.getByText('已移到「已删除」。原请求和草稿仍可恢复。', { exact: true }).waitFor();
  const deleted = await ledger(page);
  assert.equal(deleted.inbox[0].state, 'delivery_unknown');
  assert.equal(deleted.organization[deleted.inbox[0].session_id].deleted, true);
  checks.push('unknown delivery can be checked and moved to deleted without resending or settling the attempt');
  await page.close();

  await open('image', 390);
  await textbox(page).fill('已有图片说明');
  await button(page, '换识图模型').click();
  await button(page, '追加到草稿').click();
  await page.locator('.workspace-conversation-thumbnail img').waitFor();
  await page.waitForFunction(() => document.querySelector('.workspace-conversation-thumbnail img')?.naturalWidth > 1);
  assert.equal(await textbox(page).inputValue(), '已有图片说明\n\n等待恢复的消息');
  await page.locator('.conversation-composer-model-menu[open]').waitFor();
  await button(page, 'GPT-6.2 Sol').click();
  const geometry = await page.locator('.workspace-conversation-thumbnail img').evaluate(image => {
    const bounds = image.getBoundingClientRect();
    return { x: bounds.x, y: bounds.y, width: bounds.width, height: bounds.height,
      naturalWidth: image.naturalWidth, viewport: innerWidth, documentWidth: document.documentElement.scrollWidth };
  });
  assert.equal(geometry.documentWidth, geometry.viewport);
  assert.ok(geometry.x >= 0 && geometry.x + geometry.width <= geometry.viewport);
  writeFileSync(resolve(runtime.directory, 'recovered-image-narrow-geometry.json'), JSON.stringify(geometry, null, 2));
  await page.screenshot({ path: resolve(runtime.directory, 'recovered-image-narrow.png') });
  await button(page, '发送').click();
  await page.getByText('原对话已继续。', { exact: true }).waitFor();
  const imageAttempts = (await ledger(page)).inbox;
  assert.deepEqual(imageAttempts.map(item => [item.state, item.had_attachments]),
    [['failed', true], ['completed', true]]);
  assert.equal(new Set(imageAttempts.map(item => item.request_id)).size, 2);
  checks.push('failed image restores draft, opens model picker, and sends once as a new request');

  assert.deepEqual(errors, []);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ checks, errors }, null, 2));
  console.log(JSON.stringify({ passed: true, groups: checks.length, evidence: runtime.directory }));
} catch (error) {
  await page?.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {});
  throw error;
} finally {
  await browser.close();
  await server.close();
}
