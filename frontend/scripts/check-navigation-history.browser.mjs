import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { writeFileSync } from 'node:fs';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..'); const runtime = createRuntime('navigation-history', { shortTemporary: true });
const require = createRequire(import.meta.url); const { chromium } = process.env.PLAYWRIGHT_MODULE ? await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href) : require('playwright');
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()], server: { host: '127.0.0.1', port: 0 } });
await server.listen(); const browser = await chromium.launch({ headless: true, channel: 'msedge' }); const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
const checks = [], matrix = [], errors = []; page.on('pageerror', error => errors.push(error.message));
const pagination = () => page.getByRole('navigation', { name: '项目工作分页', exact: true });
const openMission = async () => {
  await page.locator('[data-work-id="mission:navigation-mission"]').click();
  await page.locator('.project-overview-detail').getByRole('button', { name: '打开协作任务', exact: true }).click();
  await page.locator('.mission-detail').waitFor();
};
const openRun = async () => {
  await page.locator('.mission-detail').getByRole('button', { name: '查看实现结果的来源运行', exact: true }).first().click();
  await page.locator('.workflow-page').waitFor(); await page.getByLabel('运行状态筛选', { exact: true }).waitFor();
};
try {
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/navigation-history.html`, { timeout: 120000, waitUntil: 'domcontentloaded' });
  await pagination().getByText('共 26 项 · 第 1 / 2 页', { exact: true }).waitFor();
  await pagination().getByRole('button', { name: '下一页', exact: true }).click(); await openMission(); await openRun();
  assert.deepEqual(await page.evaluate(() => window.navigationFixture.stack().map(frame => frame.target.page)), ['workspaces', 'tasks']);
  await page.getByLabel('运行状态筛选', { exact: true }).selectOption('succeeded');
  await page.getByLabel('运行工作流筛选', { exact: true }).selectOption('navigation.workflow');
  const scroll = await page.evaluate(() => {
    const values = {};
    for (const [key, selector] of Object.entries({ details: '.workflow-detail-panel', body: '.workflow-detail-body', list: '.workflow-run-list' })) { const node = document.querySelector(selector); node.scrollTop = 180; values[key] = node.scrollTop; }
    return values;
  });
  assert.ok(Object.values(scroll).some(value => value > 0), 'the source run includes a real scrollable reading area');
  await page.getByRole('button', { name: '帮助中心', exact: true }).click(); await page.getByRole('heading', { name: '帮助中心', exact: true }).waitFor();
  assert.equal(await page.locator('.app-history-back').getAttribute('aria-label'), '返回运行记录');
  await page.locator('.app-history-back').click();
  await page.getByLabel('运行状态筛选', { exact: true }).waitFor();
  assert.equal(await page.getByLabel('运行状态筛选', { exact: true }).inputValue(), 'succeeded');
  assert.equal(await page.getByLabel('运行工作流筛选', { exact: true }).inputValue(), 'navigation.workflow');
  await page.waitForFunction(values => Object.entries(values).every(([key, top]) => Math.abs(document.querySelector({ details: '.workflow-detail-panel', body: '.workflow-detail-body', list: '.workflow-run-list' }[key]).scrollTop - top) <= 1), scroll);
  checks.push('project-to-mission-to-run-source-stack-and-run-filters-reading-position-return');
  for (const styleId of ['himind', 'graphite', 'paper']) for (const colorMode of ['light', 'dark']) {
    await page.setViewportSize({ width: 1013, height: 680 });
    await page.evaluate(async preferences => (await import('/src/appearance/store.ts')).updateAppearance(preferences), { styleId, colorMode, density: 'compact' });
    assert.equal(await page.getByLabel('运行状态筛选', { exact: true }).inputValue(), 'succeeded');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    const colors = await page.evaluate(() => {
      const group = document.querySelector('.workflow-mode-tabs'); const active = group.querySelector('button.active');
      const probe = document.createElement('i'); probe.style.cssText = 'position:fixed;width:0;height:0;visibility:hidden'; document.body.append(probe);
      const role = name => { probe.style.backgroundColor = `var(${name})`; return getComputedStyle(probe).backgroundColor; };
      const values = { group: getComputedStyle(group).backgroundColor, selected: getComputedStyle(active).backgroundColor, text: getComputedStyle(active).color, panelRole: role('--color-panel'), selectedRole: role('--color-selected'), textRole: role('--color-text') };
      probe.remove(); return values;
    });
    assert.equal(colors.group, colors.panelRole); assert.equal(colors.selected, colors.selectedRole); assert.equal(colors.text, colors.textRole);
    const back = await page.locator('.app-history-back').boundingBox(); assert.ok(back.width >= 32 && back.height >= 32);
    await page.screenshot({ path: resolve(runtime.directory, `${styleId}-${colorMode}.png`) }); matrix.push({ styleId, colorMode, back, colors });
  }
  await page.setViewportSize({ width: 360, height: 680 });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  assert.ok(await page.locator('.app-window-controls').evaluate(node => node.getBoundingClientRect().right <= innerWidth));
  await page.screenshot({ path: resolve(runtime.directory, 'history-360.png') });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.keyboard.press('Alt+ArrowLeft'); await page.locator('.mission-detail').waitFor();
  await page.locator('.app-history-back').click();
  await pagination().getByText('共 26 项 · 第 2 / 2 页', { exact: true }).waitFor();
  await page.waitForFunction(() => document.activeElement?.getAttribute('data-work-id') === 'mission:navigation-mission');
  assert.equal(await page.locator('[data-work-id="mission:navigation-mission"]').getAttribute('aria-expanded'), 'true');
  checks.push('six-theme-surfaces-360-window-controls-alt-left-and-project-selection-page-focus-return');
  await page.locator('.project-overview-detail').getByRole('button', { name: '打开协作任务', exact: true }).click(); await page.locator('.mission-detail').waitFor(); await openRun();
  await page.getByRole('button', { name: '返回项目工作记录', exact: true }).click();
  await pagination().getByText('共 26 项 · 第 2 / 2 页', { exact: true }).waitFor();
  assert.equal(await page.locator('.app-history-back').count(), 0);
  checks.push('direct-project-shortcut-restores-the-original-page-and-removes-intermediate-frames');
  await page.evaluate(() => window.navigationFixture.navigate({ page: 'tasks', activityId: 'missing-record', navigation: 'push' }));
  await page.getByText('这项任务记录暂不可用，可返回来源位置或重新读取。', { exact: true }).waitFor();
  await page.locator('.app-history-back').click(); await pagination().waitFor();
  await page.evaluate(() => window.navigationFixture.navigate('workspaces'));
  assert.equal(await page.locator('.app-history-back').count(), 0);
  checks.push('unavailable-source-record-is-explicit-and-root-navigation-clears-history');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: true, coverage: 'shared-navigation-model-real-shell-project-mission-run-fixture-no-production-execution', checks, matrix, errors }, null, 2));
  console.log(JSON.stringify({ passed: true, checks, evidence: runtime.directory }));
} catch (error) { await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {}); writeFileSync(resolve(runtime.directory, 'failure.txt'), String(error) + '\n' + JSON.stringify({ checks, matrix, errors })); throw error; }
finally { await browser.close(); await server.close(); }
