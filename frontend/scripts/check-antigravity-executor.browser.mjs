import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { selectExecutor, selectPermission, permissionTrigger } from './fixtures/conversation-controls.mjs';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.ANTIGRAVITY_EXECUTOR_EVIDENCE || resolve(root, '../.himind/reviews/20261212-antigravity-conversation-executor/browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, configFile: false, cacheDir: resolve(evidence, 'vite-cache'), plugins: [react(), {
  name: 'antigravity-executor-fixture', configureServer(vite) {
    vite.middlewares.use('/__antigravity', async (_, response) => {
      response.setHeader('Content-Type', 'text/html');
      response.end(await vite.transformIndexHtml('/__antigravity', '<!doctype html><html lang="zh"><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>'));
    });
  },
}], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const cases = [], errors = [];
let page;
try {
  for (const scenario of ['success', 'auth', 'missing']) {
    page = await browser.newPage({ viewport: { width: 1200, height: 850 } });
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/__antigravity?antigravity&${scenario}`, { timeout: 120000 });
    await page.getByText('还没有对话，发送消息即可新建。').waitFor();
    await selectExecutor(page, 'acp.antigravity');
    await page.getByRole('button', { name: '新建对话', exact: true }).click();
    const draft = page.getByRole('textbox', { name: '消息', exact: true });
    await draft.fill('隔离 UI 验证');
    assert.match(await permissionTrigger(page).innerText(), /权限待确认/);
    assert(await page.getByRole('button', { name: '发送', exact: true }).isDisabled());
    await selectPermission(page, 'full_access');
    if (scenario === 'missing') {
      assert(await page.getByRole('button', { name: '发送', exact: true }).isDisabled());
      await page.getByRole('button', { name: '安装指南', exact: true }).click();
      assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-opened-external-url')), 'https://antigravity.google/docs/ide/extensions/acp/');
    } else {
      const menu = page.locator('.conversation-composer-model-menu');
      await menu.locator('summary').click();
      if (scenario === 'auth') {
        await page.getByText('请先登录 Antigravity CLI', { exact: true }).waitFor();
        await menu.getByRole('button', { name: '管理执行器', exact: true }).waitFor();
        assert.equal(await page.evaluate(() => Number(sessionStorage.getItem('fixture-create-count') || '0')), 0);
      } else {
        await page.getByRole('button', { name: 'Gemini Fixture B', exact: true }).click();
        assert.equal(await page.evaluate(() => Number(sessionStorage.getItem('fixture-create-count') || '0')), 0);
        await page.getByRole('button', { name: '发送', exact: true }).click();
        await page.getByRole('button', { name: '停止本轮', exact: true }).waitFor();
        const input = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
        assert.equal(input.runtime_provider, 'acp.antigravity');
        assert.equal(input.execution_access, 'full_access');
        const lifecycle = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-model-lifecycle')));
        assert.deepEqual(lifecycle, ['create', 'model.set', 'send']);
        await page.getByRole('button', { name: '停止本轮', exact: true }).click();
        await page.getByText('本轮已停止', { exact: true }).waitFor();
      }
    }
    const geometry = await page.locator('.workspace-conversation-compose').evaluate(element => {
      const rect = element.getBoundingClientRect();
      return { x: rect.x, y: rect.y, width: rect.width, height: rect.height, viewport: [innerWidth, innerHeight], overflow: document.documentElement.scrollWidth > innerWidth };
    });
    assert.equal(geometry.overflow, false);
    await page.screenshot({ path: resolve(evidence, scenario + '.png') });
    cases.push({ scenario, geometry, status: 'passed' });
    await page.close();
  }
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ boundary: 'production conversation UI with mocked native service', cases, errors, realModelCalls: 0 }, null, 2));
  console.log(`Antigravity executor UI: ${cases.length} scenarios passed`);
} catch (error) {
  if (page && !page.isClosed()) await page.screenshot({ path: resolve(evidence, 'failure.png') });
  writeFileSync(resolve(evidence, 'failure.json'), JSON.stringify({ cases, errors, error: String(error), stack: error.stack }, null, 2));
  throw error;
} finally { await browser.close(); await server.close(); }
