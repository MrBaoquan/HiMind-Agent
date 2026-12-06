import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { selectExecutor, showSessionDetails } from './fixtures/conversation-controls.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.CODEX_STEER_EVIDENCE || resolve(root, '../target/conversation-ui/codex-steer/browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false,
  plugins: [react(), { name: 'codex-steer-fixture', configureServer(vite) {
    vite.middlewares.use('/__steer', async (_request, response) => {
      response.setHeader('Content-Type', 'text/html');
      response.end(await vite.transformIndexHtml('/__steer', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>'));
    });
  } }], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const contexts = [], errors = [], cases = [], geometry = [];
const url = `http://127.0.0.1:${server.httpServer.address().port}/__steer`;
const original = '先分析列表分页问题。';
const addition = '优先检查筛选条件切换时的旧请求。';
const backend = page => page.evaluate(() => JSON.parse(localStorage.getItem('managed-conversation-browser-backend')));
const calls = page => page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-steer-calls') || '[]'));
async function fixture(query = 'steer=1', provider = 'personal.codex') {
  const context = await browser.newContext({ viewport: { width: 1200, height: 850 } }); contexts.push(context);
  const page = await context.newPage(); page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${url}?${query}`);
  if (provider !== 'personal.codex') await selectExecutor(page, provider);
  await page.getByRole('button', { name: '新建对话', exact: true }).click();
  const input = page.getByRole('textbox', { name: '消息', exact: true });
  await input.fill(original); await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.getByRole('button', { name: '停止本轮', exact: true }).waitFor();
  return { page, input, append: page.getByRole('button', { name: '追加到当前轮次', exact: true }) };
}
try {
  const active = await fixture();
  await active.append.waitFor();
  assert.equal(await active.append.isDisabled(), true);
  await active.input.fill('   '); assert.equal(await active.append.isDisabled(), true);
  await active.input.fill(addition);
  await active.input.press('Enter');
  assert.equal((await calls(active.page)).length, 0, 'Enter does not steer while a turn is running');
  assert.equal(await active.input.inputValue(), addition + '\n');
  await active.input.fill(addition);
  const before = await backend(active.page);
  await active.append.click();
  await active.page.getByText('已追加到原轮次。', { exact: true }).waitFor();
  await active.page.waitForFunction(() => document.activeElement === document.querySelector('textarea[aria-label="消息"]'));
  assert.equal(await active.input.inputValue(), '');
  assert.equal(await active.page.getByText('消息已接受，等待开始', { exact: true }).count(), 0);
  assert.equal(await active.page.getByRole('button', { name: '停止本轮', exact: true }).count(), 1);
  const after = await backend(active.page);
  assert.equal(after.events.filter(row => row.event.event_type === 'turn.started').length, 1);
  assert.equal(after.events.filter(row => row.event.event_type === 'message.user').length, 2);
  const submitted = (await calls(active.page))[0];
  assert.equal(submitted.id, before.sessions[0].session_id);
  assert.equal(submitted.expected, before.events[0].event.turn_id);
  assert.equal(after.events.at(-1).event.turn_id, submitted.expected);
  cases.push('empty-and-whitespace-drafts-cannot-steer', 'enter-keeps-running-draft-without-implicit-steer', 'explicit-steer-stays-in-original-turn-without-awaiting-new-start', 'successful-steer-clears-only-submitted-draft-and-restores-composer-focus');
  await showSessionDetails(active.page);
  const details = active.page.getByRole('region', { name: '会话详情', exact: true });
  await details.getByText('详细能力', { exact: true }).click();
  await details.getByText('当前连接未启用消息排队。', { exact: true }).waitFor();
  assert.equal(await details.getByText('运行中可写草稿，主动追加到当前轮次。', { exact: true }).count(), 1);
  await active.page.getByRole('button', { name: '关闭会话详情', exact: true }).click();
  await active.input.fill(addition);
  for (const [width, height] of [[360, 768], [1013, 675], [1440, 900]]) {
    await active.page.setViewportSize({ width, height });
    const result = await active.append.evaluate(button => {
      const rect = button.getBoundingClientRect();
      const stop = [...button.parentElement.querySelectorAll('button')].at(-1).getBoundingClientRect();
      return { width: innerWidth, height: innerHeight, left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom,
        stopRight: stop.right, stopBottom: stop.bottom, overflow: document.documentElement.scrollWidth > innerWidth,
        hit: button.contains(document.elementFromPoint((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2)) };
    });
    assert.ok(!result.overflow && result.hit && result.left >= 0 && result.right <= width + 1 && result.stopRight <= width + 1 && result.bottom <= height && result.stopBottom <= height);
    geometry.push(result);
    await active.page.screenshot({ path: resolve(evidence, `steer-${width}x${height}.png`) });
  }
  cases.push('capabilities-explain-native-steer-and-disabled-experimental-queue', 'steer-and-stop-are-operable-at-360-1013-1440');
  await active.page.getByRole('button', { name: '停止本轮', exact: true }).click();
  await active.page.getByText('本轮已停止', { exact: true }).waitFor();
  assert.equal(await active.append.count(), 0);
  assert.equal(await active.input.inputValue(), addition);
  cases.push('stopping-removes-steer-and-keeps-unsent-draft');
  const stopping = await fixture('steer=1&stop-delayed=1');
  await stopping.input.fill(addition);
  await stopping.page.getByRole('button', { name: '停止本轮', exact: true }).click();
  const stopPending = stopping.page.getByRole('button', { name: '正在停止', exact: true });
  await stopPending.waitFor();
  const stoppingLabel = stopping.page.getByText('正在等待执行器确认停止', { exact: true });
  await stopping.page.locator('form.workspace-conversation-compose').getByRole('status').filter({ has: stoppingLabel }).waitFor();
  assert.equal(await stoppingLabel.count(), 1);
  assert.equal(await stopPending.isDisabled(), true);
  assert.equal(await stopping.append.count(), 0);
  assert.equal(await stopping.input.inputValue(), addition);
  assert.equal(await stopping.input.isEditable(), true);
  await stopping.page.evaluate(() => window.dispatchEvent(new Event('fixture-finish-stop')));
  await stopping.page.getByText('本轮已停止', { exact: true }).waitFor();
  await stoppingLabel.waitFor({ state: 'hidden' });
  cases.push('cancel-acknowledgement-blocks-steering-while-native-turn-settles');

  const expired = await fixture('steer=1&steer-expired=1');
  await expired.input.fill(addition); await expired.append.click();
  await expired.page.getByText('追加未被接受，草稿已保留。请核对当前轮次。', { exact: true }).waitFor();
  await expired.page.waitForFunction(() => document.activeElement === document.querySelector('textarea[aria-label="消息"]'));
  assert.equal(await expired.input.inputValue(), addition);
  assert.equal((await backend(expired.page)).events.filter(row => row.event.event_type === 'message.user').length, 1);
  assert.equal(await expired.page.evaluate(() => localStorage.getItem('workspace-conversation-pending.v1:fixture-project')), null);
  cases.push('expired-turn-is-rejected-with-draft-focus-and-no-new-message');

  const uncertain = await fixture('steer=1&steer-uncertain=1');
  await uncertain.input.fill(addition); await uncertain.append.click();
  await uncertain.page.getByRole('button', { name: '更多发送操作', exact: true }).waitFor();
  const deliveryLabel = uncertain.page.getByText('消息投递待核对', { exact: true });
  await uncertain.page.locator('form.workspace-conversation-compose').getByRole('status').filter({ has: deliveryLabel }).waitFor();
  assert.equal(await deliveryLabel.count(), 1);
  assert.equal(await uncertain.input.inputValue(), '');
  await uncertain.input.fill('追加待核对时写的新草稿。');
  const pending = await uncertain.page.evaluate(() => JSON.parse(localStorage.getItem('workspace-conversation-pending.v1:fixture-project')));
  assert.equal(pending.operation, 'steer'); assert.equal(pending.expected_turn_id, (await calls(uncertain.page))[0].expected);
  await uncertain.page.reload();
  await uncertain.page.getByRole('button', { name: '更多发送操作', exact: true }).waitFor();
  assert.equal((await calls(uncertain.page)).length, 1);
  assert.equal(await uncertain.append.isDisabled(), true);
  assert.equal(await uncertain.input.inputValue(), '追加待核对时写的新草稿。');
  assert.equal(await uncertain.input.isEditable(), true, 'an uncertain steer blocks submission while the next draft remains editable');
  await uncertain.page.getByRole('button', { name: '停止本轮', exact: true }).click();
  await uncertain.page.getByRole('button', { name: '更多发送操作', exact: true }).waitFor();
  await uncertain.page.getByRole('button', { name: '更多发送操作', exact: true }).click();
  await uncertain.page.getByRole('button', { name: '刷新状态', exact: true }).click();
  await uncertain.page.getByText('已追加到原轮次。', { exact: true }).waitFor();
  assert.equal(await uncertain.input.inputValue(), '追加待核对时写的新草稿。');
  assert.equal((await calls(uncertain.page)).length, 1);
  assert.equal((await backend(uncertain.page)).events.filter(row => row.event.event_type === 'turn.started').length, 1);
  assert.equal((await backend(uncertain.page)).events.filter(row => row.event.event_type === 'message.user').length, 2);
  assert.equal(await uncertain.append.count(), 0);
  cases.push('uncertain-steer-survives-reload-with-original-request-and-turn', 'uncertain-steer-never-replays-or-becomes-a-new-turn', 'accepted-steer-can-be-reconciled-after-stop-without-reopening-turn');

  const missing = await fixture('steer=1&steer-before-ledger=1');
  await missing.input.fill(addition);
  await missing.append.click();
  await missing.page.getByRole('button', { name: '更多发送操作', exact: true }).waitFor();
  await missing.page.reload();
  await missing.page.getByRole('button', { name: '更多发送操作', exact: true }).click();
  await missing.page.getByRole('button', { name: '刷新状态', exact: true }).click();
  const restore = missing.page.getByRole('button', { name: '恢复追加', exact: true });
  await restore.waitFor();
  assert.equal((await calls(missing.page)).length, 1);
  assert.equal(await missing.input.inputValue(), '');
  await restore.click();
  await missing.page.getByText('已追加到原轮次。', { exact: true }).waitFor();
  const attempts = await calls(missing.page);
  assert.equal(attempts.length, 2);
  assert.deepEqual(attempts[1], attempts[0]);
  assert.equal((await backend(missing.page)).events.filter(row => row.event.event_type === 'message.user').length, 2);
  assert.equal((await backend(missing.page)).events.filter(row => row.event.event_type === 'turn.started').length, 1);
  cases.push('pre-ledger-ipc-failure-requires-explicit-recovery-and-keeps-original-identity');

  const prepared = await fixture('steer=1&steer-before-ledger=1&steer-prepared-race=1');
  await prepared.input.fill(addition);
  await prepared.append.click();
  await prepared.page.getByRole('button', { name: '更多发送操作', exact: true }).click();
  await prepared.page.getByRole('button', { name: '刷新状态', exact: true }).click();
  await prepared.page.getByRole('button', { name: '恢复追加', exact: true }).click();
  await prepared.page.getByText('投递结果仍待确认，消息未重新发送。', { exact: true }).waitFor();
  assert.equal((await calls(prepared.page)).length, 1);
  assert.equal(await prepared.input.inputValue(), '');
  cases.push('recovery-rechecks-ledger-and-never-dispatches-a-prepared-request');

  const delayed = await fixture('steer=1&steer-delayed=1');
  await delayed.input.fill(addition); await delayed.append.click();
  await delayed.page.waitForFunction(() => JSON.parse(sessionStorage.getItem('fixture-steer-calls') || '[]').length === 1);
  await delayed.page.evaluate(() => window.dispatchEvent(new Event('fixture-start-next-turn')));
  await delayed.page.evaluate(() => window.dispatchEvent(new Event('fixture-settle-steer')));
  await delayed.page.getByText('追加未被接受，草稿已保留。请核对当前轮次。', { exact: true }).waitFor();
  assert.equal(await delayed.input.inputValue(), addition);
  assert.equal((await calls(delayed.page)).length, 1);
  assert.equal((await backend(delayed.page)).events.some(row => row.event.payload.content === addition), false);
  cases.push('late-steer-cannot-land-in-new-active-turn');

  for (const provider of ['personal.claude', 'acp.deepseek-harness']) {
    const unsupported = await fixture('steer=1', provider);
    await unsupported.input.fill(addition);
    assert.equal(await unsupported.append.count(), 0);
    assert.equal((await calls(unsupported.page)).length, 0);
  }
  const oldOwner = await fixture('');
  await oldOwner.input.fill(addition); assert.equal(await oldOwner.append.count(), 0);
  cases.push('other-executors-and-owners-without-capability-have-no-steer-action');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', cases, geometry, errors }, null, 2));
  console.log(`Codex steer browser fixture: ${cases.length} scenarios passed`);
} catch (error) {
  for (const [index, context] of contexts.entries()) for (const page of context.pages()) await page.screenshot({ path: resolve(evidence, `failure-${index}.png`) }).catch(() => {});
  throw error;
} finally { await browser.close(); await server.close(); }
