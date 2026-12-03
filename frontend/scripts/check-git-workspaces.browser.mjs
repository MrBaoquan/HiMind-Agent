import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('git-workspaces', { shortTemporary: true });
const server = await createServer({
  root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const browser = await chromium.launch({ channel: 'msedge' });
const page = await browser.newPage({ viewport: { width: 1280, height: 820 }, reducedMotion: 'reduce' });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const checks = [];
const shot = name => page.screenshot({ path: resolve(runtime.directory, name + '.png') });

try {
  const origin = 'http://127.0.0.1:' + server.httpServer.address().port;
  await page.goto(origin + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&git-workspaces', { timeout: 120000, waitUntil: 'domcontentloaded' });
  const sidebar = page.locator('#shell-sidebar');
  const project = sidebar.getByRole('button', { name: '工作区 · 项目看板（2）', exact: true });
  await project.waitFor();
  assert.equal(await sidebar.getByRole('button', { name: '交付工具', exact: true }).count(), 1);
  assert.equal(await sidebar.getByRole('button', { name: /工作区 · 交付工具/ }).count(), 0);
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-git-status-reads')), null);
  checks.push('per-project count and no Git affordance for a non-Git project');

  await project.click();
  const drawer = page.getByRole('dialog', { name: /工作区.*项目看板/ });
  await drawer.getByRole('button', { name: /feature\/linked/ }).click();
  await drawer.getByText('trunk · 主工作区', { exact: true }).waitFor();
  await drawer.getByText('外部工作区', { exact: true }).waitFor();
  await drawer.getByText('有未提交改动', { exact: true }).waitFor();
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-git-status-reads'))), ['C:/fixture/linked-workspace']);
  await shot('workspace-details-1280');
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '工作区 · 项目看板（2）');
  checks.push('details are lazy and Escape returns focus');

  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  const header = page.locator('.conversation-reading-header');
  const current = header.getByRole('button', { name: '当前工作区 · trunk', exact: true });
  await current.waitFor();
  await page.setViewportSize({ width: 360, height: 720 });
  await page.evaluate(async () => {
    const appearance = await import('/src/appearance/store.ts');
    appearance.updateAppearance({ styleId: 'graphite', colorMode: 'dark', density: 'compact' });
  });
  await current.click();
  await drawer.getByRole('heading', { name: '关联对话（2）', exact: true }).waitFor();
  await drawer.getByRole('button', { name: '发布前检查', exact: true }).waitFor();
  const bounds = await drawer.boundingBox();
  assert.ok(bounds && bounds.x >= 0 && bounds.x + bounds.width <= 360);
  assert.equal(await drawer.evaluate(node => node.scrollWidth > node.clientWidth), false);
  await shot('workspace-conversations-dark-360');
  await page.keyboard.press('Escape');
  await current.waitFor();
  checks.push('current-workspace details associate both conversations in a narrow dark window');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ checks, errors, viewport: bounds }, null, 2));
  console.log(JSON.stringify({ passed: true, groups: checks.length, evidence: runtime.directory }));
} catch (error) {
  await shot('failure').catch(() => {});
  throw error;
} finally {
  await browser.close();
  await server.close();
}
