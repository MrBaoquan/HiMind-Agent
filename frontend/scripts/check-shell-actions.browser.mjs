import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.SHELL_ACTIONS_EVIDENCE || resolve(root, '../target/shell-actions-browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false, plugins: [react(), {
  name: 'shell-actions-fixture', configureServer(vite) { vite.middlewares.use('/__shell', async (_request, response) => {
    response.setHeader('Content-Type', 'text/html');
    response.end(await vite.transformIndexHtml('/__shell', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/shell-actions.tsx"></script></body></html>'));
  }); },
}], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const errors = [], checks = [], geometry = [];
const url = `http://127.0.0.1:${server.httpServer.address().port}/__shell`;
try {
  for (const width of [1280, 1024, 900, 680]) {
    const page = await browser.newPage({ viewport: { width, height: 820 } });
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(url);
    const help = page.getByRole('button', { name: '帮助中心', exact: true });
    const tasks = page.locator('.app-status-chip');
    await help.waitFor();
    const idle = await help.boundingBox();
    assert.equal(await tasks.locator('.busy-indicator').count(), 0);
    assert.match(await tasks.getAttribute('title'), /当前没有执行中的任务/);
    for (const [button, label] of [['启动一项', '1 个运行中'], ['启动多项', '12 个运行中'], ['工作台任务', '执行中']]) {
      await page.getByRole('button', { name: button, exact: true }).click();
      await tasks.getByText(label, { exact: true }).waitFor();
      assert.equal(await tasks.locator('svg.lucide-activity').count(), 1, 'task identity remains visible');
      assert.equal(await tasks.locator('.busy-indicator').count(), 1);
      const box = await help.boundingBox();
      assert.ok(Math.abs(box.x - idle.x) <= 1, 'help must not move when task state changes');
    }
    const metrics = await page.evaluate(() => {
      const selectors = ['.app-menu-bar', '.app-menu-drag-space', '.app-title-actions', '.app-status-chip', '.app-help-button', '.app-window-controls'];
      return Object.fromEntries(selectors.map(selector => {
        const element = document.querySelector(selector), box = element.getBoundingClientRect(), style = getComputedStyle(element);
        return [selector, { left: box.left, right: box.right, top: box.top, bottom: box.bottom, width: box.width, height: box.height,
          paddingLeft: style.paddingLeft, paddingRight: style.paddingRight, gap: style.gap }];
      }));
    });
    const b = metrics['.app-help-button'], t = metrics['.app-status-chip'], c = metrics['.app-window-controls'];
    assert.ok(b.width >= 40 && b.height >= 40 && t.width >= 40 && t.height >= 40);
    assert.ok(Math.abs(b.top - t.top) <= 1 && Math.abs(b.bottom - t.bottom) <= 1);
    assert.ok(b.left >= t.right + 4 && c.left >= b.right + 8 && c.right <= width, JSON.stringify(metrics));
    geometry.push({ width, metrics });
    await help.click();
    await page.getByRole('heading', { name: 'help', exact: true }).waitFor();
    assert.equal(await help.getAttribute('aria-current'), 'page');
    assert.equal(await tasks.getAttribute('aria-current'), null);
    await tasks.click();
    await page.getByRole('heading', { name: 'work', exact: true }).waitFor();
    assert.equal(await tasks.getAttribute('aria-current'), null, 'execution shortcut opens a filtered collection rather than selecting a primary page');
    await tasks.press('Tab');
    assert.equal(await help.evaluate(element => document.activeElement === element), true);
    assert.equal(await help.evaluate(element => getComputedStyle(element).outlineStyle), 'solid');
    await help.press('Enter');
    await page.getByRole('heading', { name: 'help', exact: true }).waitFor();
    await page.getByRole('button', { name: '帮助', exact: true }).click();
    await page.getByRole('menuitem', { name: '使用帮助', exact: true }).waitFor();
    await help.click();
    assert.equal(await page.getByRole('menu').count(), 0);
    await page.emulateMedia({ reducedMotion: 'reduce' });
    assert.equal(await tasks.locator('.busy-indicator').evaluate(element => getComputedStyle(element).animationName), 'spin',
      'the shared busy indicator remains animated with reduced motion');
    await page.getByRole('button', { name: '结束任务', exact: true }).click();
    await page.waitForFunction(() => !document.querySelector('.app-status-chip.running'));
    assert.equal(await tasks.locator('.busy-indicator').count(), 0);
    await page.screenshot({ path: resolve(evidence, `idle-${width}.png`) });
    checks.push(`idle/running/multiple/dashboard/navigation/keyboard/reduced-motion/geometry ${width}`);
    await page.close();
  }
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ result: 'PASS', checks, errors, geometry }, null, 2));
  console.log(`PASS ${checks.length} titlebar scenario groups; no browser errors`);
} catch (error) {
  writeFileSync(resolve(evidence, 'failure.json'), JSON.stringify({ error: String(error), checks, errors, geometry }, null, 2));
  throw error;
} finally { await browser.close(); await server.close(); }
