import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.RETIREMENT_UI_EVIDENCE || resolve(root, '../target/conversation-ui/retirement-settings/browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false, plugins: [react(), {
  name: 'retirement-settings-fixture',
  configureServer(vite) {
    vite.middlewares.use('/__retirement', async (_request, response) => {
      response.setHeader('Content-Type', 'text/html');
      response.end(await vite.transformIndexHtml('/__retirement', '<!doctype html><html lang="zh-CN"><head><link rel="icon" href="data:,"></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/builtin-retirement.tsx"></script></body></html>'));
    });
  }
}], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const errors = [];
const checks = [];
try {
  const page = await browser.newPage({ viewport: { width: 1376, height: 862 } });
  page.on('pageerror', error => errors.push(error.message));
  const url = 'http://127.0.0.1:' + server.httpServer.address().port + '/__retirement';
  await page.goto(url + '?legacy=1');
  const picker = page.getByRole('combobox', { name: '远程任务执行工具' });
  await picker.waitFor();
  assert.equal(await picker.inputValue(), 'himind.builtin');
  assert.equal(await picker.locator('option[value="himind.builtin"]').isDisabled(), true);
  await page.getByText('旧版内置执行器已退役，请选择新的执行工具。', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: /安装 HiMind AI|修复 HiMind AI|卸载 HiMind AI/ }).count(), 0);
  assert.equal(await page.locator('.builtin-ai-runtime-card').count(), 0);
  assert.deepEqual(await page.evaluate(() => window.retirementFixture.writes), []);
  assert.deepEqual(await page.evaluate(() => window.retirementFixture.deprecatedCalls), []);
  checks.push('opening-preserves-legacy-config-with-disabled-retired-option', 'no-embedded-runtime-install-update-repair-uninstall', 'no-deprecated-runtime-read-or-poll-on-mount');
  await page.screenshot({ path: resolve(evidence, 'legacy-settings-1376x862.png') });
  await picker.selectOption('personal.codex');
  assert.deepEqual(await page.evaluate(() => window.retirementFixture.writes), [{ enabled: false, access_mode: 'exhibit_linked', default_provider: 'personal.codex' }]);
  assert.equal(await picker.locator('option[value="himind.builtin"]').count(), 0);
  checks.push('explicit-codex-choice-saves-without-enabling-remote-tasks');
  await page.setViewportSize({ width: 1013, height: 675 });
  await page.screenshot({ path: resolve(evidence, 'retired-settings-1013x675.png') });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  await page.getByRole('button', { name: 'AI 服务目录', exact: true }).click();
  await page.getByRole('button', { name: '新增 AI 服务', exact: true }).waitFor();
  await page.getByText('暂无本机 AI 服务，点「新增 AI 服务」连接一个模型来源。', { exact: true }).waitFor();
  await page.getByRole('button', { name: '新增 AI 服务', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('heading', { name: '新增 AI 服务 · 连接服务' }).waitFor();
  await page.screenshot({ path: resolve(evidence, 'external-service-creation-1013x675.png') });
  await page.keyboard.press('Escape');
  checks.push('external-ai-service-directory-and-creation-still-operable');
  await page.goto(url);
  await picker.waitFor();
  assert.equal(await picker.inputValue(), 'personal.codex');
  assert.equal(await picker.locator('option[value="himind.builtin"]').count(), 0);
  assert.deepEqual(await page.evaluate(() => window.retirementFixture.writes), []);
  assert.deepEqual(await page.evaluate(() => window.retirementFixture.deprecatedCalls), []);
  checks.push('new-default-is-codex-without-writing-on-open');
  for (const query of ['', '?stale=1', '?empty=1']) {
    await page.goto(url + query);
    await page.getByRole('button', { name: '运行环境目录', exact: true }).click();
    assert.equal(await page.getByText('HiMind AI', { exact: true }).count(), 0);
    assert.equal(await page.getByText('other.retired', { exact: true }).count(), 0);
    const empty = query.includes('empty');
    assert.equal(await page.getByRole('heading', { name: '本机已安装', exact: true }).count(), empty ? 0 : 1);
    if (!empty) {
      assert.equal(await page.locator('.ai-client-row').filter({ has: page.getByText('Codex', { exact: true }) }).count(), 1);
      assert.equal(await page.getByText('官方 Harness', { exact: true }).count(), 1);
    }
    assert.deepEqual(await page.evaluate(() => window.retirementFixture.writes), []);
    assert.deepEqual(await page.evaluate(() => window.retirementFixture.deprecatedCalls), []);
    for (const width of [1280, 360, 320]) {
      await page.setViewportSize({ width, height: 900 });
      const name = `runtime-${query.includes('stale') ? 'stale' : empty ? 'empty' : 'retired'}-${width}`;
      const geometry = await page.evaluate(() => ({ width: innerWidth, documentWidth: document.documentElement.scrollWidth,
        overflow: [...document.querySelectorAll('main *')].flatMap(element => {
          const r = element.getBoundingClientRect();
          return r.width && (r.right > innerWidth + 1 || r.left < -1 || element.scrollWidth > element.clientWidth + 1)
            ? [{ tag: element.tagName, className: element.className, left: r.left, right: r.right, client: element.clientWidth, scroll: element.scrollWidth, text: element.textContent?.slice(0, 100) }] : [];
        }).slice(0, 30) }));
      writeFileSync(resolve(evidence, name + '-geometry.json'), JSON.stringify(geometry, null, 2));
      await page.screenshot({ path: resolve(evidence, name + '.png') });
      assert.ok(geometry.documentWidth <= width + 1, name + ': ' + JSON.stringify(geometry));
    }
    checks.push(`active-runtime-catalog-excludes-retired-and-preserves-official-adapter${query}`);
  }
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', checks, errors }, null, 2));
  console.log('builtin retirement browser fixture: ' + checks.length + ' checks passed');
} finally { await browser.close(); await server.close(); }
