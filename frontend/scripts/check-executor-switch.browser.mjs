import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('executor-switch', { shortTemporary: true });
const server = await createServer({
  root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const browser = await chromium.launch({ channel: 'msedge' });
const page = await browser.newPage({ viewport: { width: 1280, height: 820 }, reducedMotion: 'reduce' });
const failures = [];
page.on('pageerror', error => failures.push(error.message));

try {
  const url = 'http://127.0.0.1:' + server.httpServer.address().port + '/scripts/fixtures/conversation-entry.html';
  await page.goto(url + '?shell-entry&workspace-preview&executor-switch&background-activity', { timeout: 120000, waitUntil: 'domcontentloaded' });
  const log = page.getByRole('log', { name: '对话消息' });
  const textbox = page.getByRole('textbox', { name: '消息', exact: true });
  const button = name => page.getByRole('button', { name, exact: true });
  const trigger = page.locator('summary[data-executor]');
  const options = page.getByRole('group', { name: '执行器', exact: true });
  const waitProvider = provider => page.waitForFunction(provider =>
    document.querySelector('summary[data-executor]')?.dataset.executor === provider, provider);
  async function pick(target) {
    await trigger.click();
    await options.getByRole('button', { name: target, exact: true }).click();
  }

  await waitProvider('personal.codex');
  await page.evaluate(() => sessionStorage.setItem('fixture-executor-unavailable', '1'));
  await pick('OpenCode');
  await options.getByRole('alert').getByText(/OpenCode/).waitFor();
  await waitProvider('personal.codex');
  await trigger.press('Escape');
  await page.evaluate(() => sessionStorage.removeItem('fixture-executor-unavailable'));

  await pick('OpenCode');
  const access = page.getByRole('group', { name: '选择访问权限' });
  await access.getByRole('button', { name: '只读', exact: true }).waitFor();
  assert.equal(await page.getByRole('textbox', { name: '交接记录' }).count(), 0);
  const bounds = await access.boundingBox();
  assert.ok(bounds && bounds.x >= 0 && bounds.x + bounds.width <= page.viewportSize().width);
  await page.screenshot({ path: resolve(runtime.directory, 'switch-explicit-access.png') });
  await access.getByRole('button', { name: '只读', exact: true }).click();
  await waitProvider('acp.opencode');
  assert.equal(await page.getByText(/下一轮使用|确认下一轮切换|取消切换/).count(), 0);

  // A stale status snapshot captured before cancellation cannot restore OpenCode.
  await page.evaluate(() => sessionStorage.setItem('fixture-stale-executor-status', 'armed'));
  await page.waitForFunction(() => sessionStorage.getItem('fixture-stale-executor-status') === 'waiting');
  await pick('Codex');
  await waitProvider('personal.codex');
  await page.evaluate(() => window.dispatchEvent(new Event('fixture-settle-executor-status')));
  await page.waitForTimeout(350);
  assert.equal(await trigger.getAttribute('data-executor'), 'personal.codex');
  await pick('OpenCode');
  await access.getByRole('button', { name: '只读', exact: true }).click();
  await waitProvider('acp.opencode');
  await trigger.click();
  await button('Model B · route-b').click();
  assert.match(await trigger.innerText(), /Model B/);
  assert.equal(await page.getByRole('button', { name: '添加服务', exact: true }).count(), 0);
  await textbox.fill('继续原对话');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await waitProvider('acp.opencode');
  assert.equal(await textbox.inputValue(), '继续原对话');
  await button('发送').click();
  await log.getByText('Codex → OpenCode', { exact: true }).waitFor();
  await log.getByText('已由 acp.opencode 续答。', { exact: true }).waitFor();
  const activity = page.locator('.conversation-composer-activity');
  await activity.getByText('后台终端 · 1', {exact:true}).click();
  const stopPrevious = activity.getByRole('button', {name:'停止后台终端 12345', exact:true});
  await stopPrevious.waitFor();
  await page.screenshot({ path: resolve(runtime.directory, 'previous-executor-terminal.png') });
  await stopPrevious.click();
  await activity.waitFor({state:'hidden'});
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-background-stop'))),
    {id:'managed:workspace-preview', processId:'12345'});
  await waitProvider('acp.opencode');

  await pick('Codex');
  await waitProvider('personal.codex');
  assert.equal(await access.count(), 0);
  await textbox.fill('切回 Codex');
  await button('发送').click();
  await log.getByText('OpenCode → Codex', { exact: true }).waitFor();
  await log.getByText('已由 personal.codex 续答。', { exact: true }).waitFor();
  const sent = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-executor-send-choices')));
  assert.deepEqual(sent, [
    { provider: 'acp.opencode', model: 'himind/route-b/model-b', expectedProvider: 'acp.opencode' },
    { provider: 'personal.codex', expectedProvider: 'personal.codex' },
  ]);
  const evidence = await page.evaluate(() => ({
    state: JSON.parse(sessionStorage.getItem('fixture-executor-switch')),
    backend: JSON.parse(localStorage.getItem('managed-conversation-browser-backend')),
  }));
  assert.equal(evidence.state.segments.length, 2);
  assert.equal(new Set(evidence.state.segments.map(row => row.native_session_id)).size, 2);
  const receipts = Object.values(evidence.backend.receipts);
  assert.equal(receipts.length, 2);
  assert.deepEqual([...new Set(receipts.map(row => row.session.session_id))], ['managed:workspace-preview']);
  assert.deepEqual([...new Set(receipts.map(row => row.session.workspace_ref))], ['C:/fixture/dashboard-web']);
  await page.screenshot({ path: resolve(runtime.directory, 'executor-boundaries.png') });

  await page.goto(url + '?unified-entry&workspace-preview&target=work-item', { waitUntil: 'domcontentloaded' });
  await textbox.waitFor();
  await button('打开反馈草稿').click();
  await page.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]')?.value === '先核对这条反馈，再由我发送。');
  assert.equal(await page.getByText('为草稿关联工作目录').count(), 0);
  assert.equal(await page.getByRole('log', { name: '对话消息' }).getByText('先核对这条反馈，再由我发送。').count(), 0);
  await page.screenshot({ path: resolve(runtime.directory, 'work-item-newly-registered.png') });

  assert.deepEqual(failures, []);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({
    checks: ['failed preview preserves selection', 'stale status cannot undo cancellation', 'target model and provider are sent together', 'compatible selection completes with one pick', 'incompatible source requires explicit access', 'pending intent and draft survive reload', 'both directions keep app identity and workspace', 'segment boundaries and distinct receipts', 'handoff refreshes a newly registered workspace and opens the unsent draft', 'previous Codex terminal stays accessible after the OpenCode segment starts'],
  }, null, 2));
  console.log(JSON.stringify({ passed: true, groups: 10, evidence: runtime.directory }));
} catch (error) {
  await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {});
  throw error;
} finally {
  await browser.close();
  await server.close();
}
