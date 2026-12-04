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
  await page.goto(url + '?shell-entry&workspace-preview&executor-switch', { timeout: 120000, waitUntil: 'domcontentloaded' });
  const log = page.getByRole('log', { name: '对话消息' });
  const textbox = page.getByRole('textbox', { name: '消息', exact: true });
  const button = name => page.getByRole('button', { name, exact: true });
  async function select(target, targetAccess, initialAccess) {
    const trigger = page.locator('.conversation-toolbar-menu summary[aria-label="切换对话执行器"]');
    await trigger.click();
    await button(target).click();
    const group = page.getByRole('group', { name: '执行器交接' });
    const pack = group.getByRole('textbox', { name: '交接记录' });
    const access = group.getByRole('combobox', { name: '访问权限' });
    const confirm = group.getByRole('button', { name: '确认下一轮切换' });
    assert.equal(await access.inputValue(), initialAccess);
    if (!initialAccess) assert.ok(await confirm.isDisabled());
    assert.match(await pack.inputValue(), /项目筛选/);
    await pack.fill('保留工作目录，继续处理筛选。');
    if (initialAccess !== targetAccess) {
      await access.selectOption(targetAccess);
      await page.waitForFunction(value => document.querySelector('[aria-label="执行器交接"] select')?.value === value, targetAccess);
      assert.equal(await pack.inputValue(), '保留工作目录，继续处理筛选。');
    }
    const bounds = await group.boundingBox();
    assert.ok(bounds && bounds.x >= 0 && bounds.x + bounds.width <= page.viewportSize().width);
    await page.screenshot({ path: resolve(runtime.directory, 'switch-to-' + target.toLowerCase() + '.png') });
    await confirm.click();
    await page.getByText('下一轮使用 ' + target).waitFor();
  }
  await select('OpenCode', 'read_only', '');
  await textbox.fill('继续原对话');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.getByText('下一轮使用 OpenCode').waitFor();
  assert.equal(await textbox.inputValue(), '继续原对话');
  await button('发送').click();
  await log.getByText('Codex → OpenCode', { exact: true }).waitFor();
  await log.getByText('已由 acp.opencode 续答。', { exact: true }).waitFor();
  await select('Codex', 'read_only', 'read_only');
  await textbox.fill('切回 Codex');
  await button('发送').click();
  await log.getByText('OpenCode → Codex', { exact: true }).waitFor();
  await log.getByText('已由 personal.codex 续答。', { exact: true }).waitFor();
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
    checks: ['incompatible source requires explicit access', 'pending intent and draft survive reload', 'both directions keep app identity and workspace', 'segment boundaries and distinct receipts', 'handoff refreshes a newly registered workspace and opens the unsent draft'],
  }, null, 2));
  console.log(JSON.stringify({ passed: true, groups: 5, evidence: runtime.directory }));
} catch (error) {
  await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {});
  throw error;
} finally {
  await browser.close();
  await server.close();
}
