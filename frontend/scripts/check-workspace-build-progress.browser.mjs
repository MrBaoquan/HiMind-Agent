import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(fileURLToPath(new URL('..', import.meta.url)));
const runtime = createRuntime('browser', { shortTemporary: true });
const require = createRequire(import.meta.url);
const { chromium } = process.env.PLAYWRIGHT_MODULE
  ? await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href)
  : require('playwright');
const sources = [
  resolve(root, 'src/pages/ExtensionDevelopmentPage.tsx'),
  resolve(root, 'scripts/fixtures/workspace-build-progress.tsx'),
  resolve(root, 'styles.css'),
];
const sourceSha256 = Object.fromEntries(sources.map(path => [path.slice(root.length + 1), createHash('sha256').update(readFileSync(path)).digest('hex')]));
mkdirSync(runtime.directory, { recursive: true });
const server = await createServer({
  root,
  cacheDir: runtime.cache,
  configFile: false,
  plugins: [react()],
  server: { host: '127.0.0.1', port: 0 },
});
await server.listen();

let browser;
try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
} catch (error) {
  writeFileSync(resolve(runtime.directory, 'chromium-default-failure.txt'), String(error));
  if (process.env.CHROMIUM_EXECUTABLE) throw error;
  browser = await chromium.launch({ headless: true, channel: 'msedge' });
}

try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const address = server.httpServer.address();
  await page.goto(`http://127.0.0.1:${address.port}/scripts/fixtures/workspace-build-progress.html`);
  const button = page.locator('.development-build-button').first();
  await button.waitFor({ state: 'visible' });
  await assertButton(button, { label: '增量构建（1）', disabled: false });
  await button.click();

  const cases = [
    { stage: 'building', release: 'releaseBuild', label: '构建 1/1', status: '正在增量构建 1/1 · 示例插件', screenshot: 'building-held.png' },
    { stage: 'confirming', release: 'releaseConfirming', label: '确认候选 1/1', status: '正在测试并冻结候选 1/1 · 示例插件', screenshot: 'confirmation-held.png' },
    { stage: 'refreshing', release: 'releaseRefresh', label: '刷新状态', status: '正在刷新项目状态 · 示例插件', screenshot: 'refresh-held.png' },
  ];
  for (const item of cases) {
    await page.waitForFunction(stage => window.workspaceBuildProgressFixture?.currentStage === stage, item.stage);
    const status = page.locator('.development-workspace-copy [role="status"]');
    await status.waitFor({ state: 'visible' });
    assert.equal((await status.innerText()).trim(), item.status, `${item.stage}: visible status must name the actual phase`);
    await assertButton(button, { label: item.label, disabled: true });
    await page.screenshot({ path: resolve(runtime.directory, item.screenshot) });
    await page.evaluate(field => {
      const control = window.workspaceBuildProgressFixture;
      const release = control[field];
      if (!release) throw new Error(`No held request for ${field}`);
      control[field] = undefined;
      release();
    }, item.release);
  }

  await page.waitForFunction(() => window.workspaceBuildProgressFixture?.currentStage === null);
  await page.waitForFunction(() => document.querySelector('.development-workspace-copy [role="status"]') === null);
  await assertButton(button, { label: '增量构建（1）', disabled: false });

  const duplicateSourcePage = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  duplicateSourcePage.on('pageerror', error => errors.push(error.message));
  await duplicateSourcePage.goto(`http://127.0.0.1:${address.port}/scripts/fixtures/workspace-build-progress.html?duplicate-source-count`);
  await duplicateSourcePage.waitForTimeout(500);
  const railText = await duplicateSourcePage.locator('.development-rail').innerText();
  assert.match(railText, /58 个扩展/, `the duplicate source must retain the active-workspace count; actual rail: ${railText}; errors: ${errors.join(' | ')}`);
  const declaredCount = duplicateSourcePage.locator('.development-rail-select small').filter({ hasText: '58 个扩展' });
  assert.equal(await declaredCount.count(), 1, 'a later bound-workspace count must survive path deduplication against a local source');
  await duplicateSourcePage.close();
  assert.deepEqual(errors, [], 'the real development page must render and complete without browser errors');

  const result = {
    status: 'passed',
    scope: 'real ExtensionDevelopmentPage DOM with held build phases and duplicate-source workspace count fallback',
    source_sha256: sourceSha256,
    phases: cases.map(({ stage, label, status, screenshot }) => ({ stage, button: label, status, disabled_while_running: true, screenshot: resolve(runtime.directory, screenshot) })),
    final_state: { button: '增量构建（1）', enabled: true, status_cleared: true },
    duplicate_source_count_fallback: '58 个扩展',
  };
  const resultPath = resolve(runtime.directory, 'result.json');
  writeFileSync(resultPath, `${JSON.stringify(result, null, 2)}\n`, 'utf8');
  console.log(JSON.stringify({ ...result, receipt: resultPath }, null, 2));
} finally {
  await browser.close();
  await server.close();
}

async function assertButton(button, expected) {
  assert.equal((await button.innerText()).trim(), expected.label, 'the build action label must reflect the current phase');
  assert.equal(await button.isDisabled(), expected.disabled, 'the build action must be unavailable while work is in flight');
  assert.equal(await button.getAttribute('aria-busy'), expected.disabled ? 'true' : 'false', 'the build action must expose the busy state');
}
