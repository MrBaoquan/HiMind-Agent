import assert from 'node:assert/strict';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('visual-hierarchy', { shortTemporary: true });
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false } });
await server.listen();
const browser = await chromium.launch(process.env.CHROMIUM_EXECUTABLE
  ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : { channel: 'msedge' });
const page = await browser.newPage({ reducedMotion: 'reduce', viewport: { width: 1360, height: 840 }, timezoneId: 'UTC' });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
page.setDefaultTimeout(6500);
const fixture = async name => {
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/${name}`);
  await page.evaluate(async () => {
    await import('/src/appearance/bootstrap.ts');
    const { updateAppearance } = await import('/src/appearance/store.ts');
    await updateAppearance({ styleId: 'himind', colorMode: 'light', density: 'compact' });
    await document.fonts.ready;
  });
};
const workspace = name => fixture('desktop-ui.html?product-preview&page=' + name);
const button = name => page.getByRole('button', { name, exact: true });
async function capture(name) {
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), name);
  await page.screenshot({ path: resolve(runtime.directory, name + '.png'), animations: 'disabled' });
}

try {
  await fixture('conversation-entry.html?shell-entry&workspace-preview&craft-projects=24');
  const delivery = page.getByRole('group', { name: '本轮交付' });
  await delivery.getByText('未见验证记录', { exact: true }).waitFor();
  assert.equal(await page.locator('.managed-tool-result:visible').count(), 0);
  assert.equal(await delivery.getByRole('button', { name: /2 个文件/ }).count(), 1);
  const processDetails = page.locator('details.managed-turn-process').last();
  await processDetails.locator(':scope > summary').click();
  await processDetails.getByText('文件变更', { exact: true }).waitFor();
  await processDetails.locator(':scope > summary').click();
  await delivery.getByRole('button', { name: /2 个文件/ }).click();
  await page.getByRole('tab', { name: '变更', exact: true }).waitFor();
  await capture('delivery-review');

  await fixture('collaboration-workbench.html');
  await page.locator('.mission-overview-task-name').first().waitFor();
  const metrics = await page.evaluate(() => {
    const size = selector => parseFloat(getComputedStyle(document.querySelector(selector)).fontSize);
    return [size('.mission-detail-head .collaboration-task-status'), size('.mission-overview-task-name')];
  });
  assert.deepEqual(metrics, [13, 14]);
  assert.equal(await page.locator('.mission-current-action[data-attention=false]').count(), 1);
  await capture('mission');

  await fixture('result-catalog.html');
  await page.locator('.results-list > article').first().waitFor();
  const rows = await page.locator('.results-list > article').evaluateAll(articles => articles.filter(article => {
    const rect = article.getBoundingClientRect();
    return rect.top >= 0 && rect.bottom <= innerHeight;
  }).length);
  assert.ok(rows >= 9, 'complete records at 1360 × 840: ' + rows);
  await page.setViewportSize({ width: 360, height: 840 });
  const first = page.locator('.results-list > article').first();
  await first.locator('summary').click();
  assert.equal(await first.locator('details p strong').textContent(), await first.locator('.result-primary strong').textContent());
  await first.getByRole('button', { name: '打开来源' }).first().waitFor();
  await capture('result-evidence');
  await first.locator('summary').click();
  assert.equal(await first.locator('details[open]').count(), 0);

  await workspace('settings');
  const state = page.locator('.software-update-state');
  await state.waitFor();
  assert.equal((await state.innerText()).match(/正在读取/g)?.length, 1);
  assert.ok((await state.boundingBox()).height < 210);
  await capture('settings-narrow');
  await page.setViewportSize({ width: 1360, height: 840 });
  await workspace('schedules');
  await page.locator('.workflow-run-context.is-schedule').waitFor();
  const nextRun = await page.locator('.workflow-run-context.is-schedule > div').first().innerText();
  assert.match(nextRun, /18:00[\s\S]*UTC\+08:00/);
  assert.equal(await page.locator('.workflow-page .btn-primary:visible').count(), 1);
  await button('计划操作').click();
  await page.getByRole('menuitem', { name: '删除计划' }).click();
  await page.getByText('确认删除定时计划？', { exact: true }).waitFor();
  await button('取消').click();
  await button('立即运行').waitFor();
  await capture('schedule-after-cancel');

  await workspace('extensions');
  const filters = page.locator('.market-tools');
  await button('筛选').click();
  await filters.getByRole('combobox', { name: '安装状态' }).selectOption('installed');
  await page.locator('.extension-search-toolbar [aria-expanded=true]').click();
  await filters.waitFor({ state: 'hidden' });
  await page.getByRole('button', { name: /清除筛选 已安装/ }).click();
  await button('筛选').click();
  assert.equal(await filters.getByRole('combobox', { name: '安装状态' }).inputValue(), 'all');
  await capture('market');
  assert.deepEqual(errors, []);
  console.log(JSON.stringify({ passed: true, rows, metrics, directory: runtime.directory }));
} catch (error) {
  await page.screenshot({ path: resolve(runtime.directory, 'failure.png') });
  throw error;
} finally {
  await browser.close();
  await server.close();
}
