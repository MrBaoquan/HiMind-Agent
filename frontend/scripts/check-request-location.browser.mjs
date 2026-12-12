import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { writeFileSync } from 'node:fs';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('request-location', { shortTemporary: true });
const require = createRequire(import.meta.url);
const { chromium } = process.env.PLAYWRIGHT_MODULE ? await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href) : require('playwright');
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react(), {
  name: 'request-location-fixture', configureServer(vite) { vite.middlewares.use('/__action-location', async (_, response) => {
    response.setHeader('Content-Type', 'text/html'); response.end(await vite.transformIndexHtml('/__action-location', '<!doctype html><html lang="zh"><head><meta name="viewport" content="width=device-width,initial-scale=1"></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>'));
  }); },
}], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, channel: 'msedge' });
const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
const checks = [], matrix = [], errors = [];
page.on('pageerror', error => errors.push(error.message));
const target = requestId => ({ page: 'builtin-ai', sessionId: 'managed:workspace-preview', projectId: 'fixture-project', workspace: 'C:/fixture/dashboard-web', conversationAction: { requestId, turnId: 'preview-question' } });
const open = requestId => page.evaluate(value => window.navigateConversationFixture(value), target(requestId));
try {
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/__action-location?shell-entry&workspace-preview&live-preview&action-location`, { timeout: 120000, waitUntil: 'domcontentloaded' });
  const input = page.getByRole('textbox', { name: '消息', exact: true });
  await input.waitFor(); await input.fill('定位时保留的会话草稿');
  await open('fixture-preview-question-second');
  const second = page.locator('[data-native-request-id="fixture-preview-question-second"]');
  await second.waitFor();
  await page.waitForFunction(() => document.activeElement?.getAttribute('data-native-request-id') === 'fixture-preview-question-second');
  assert.equal(await second.getAttribute('data-native-turn-id'), 'preview-question');
  assert.equal(await input.inputValue(), '定位时保留的会话草稿');
  assert.match(await second.innerText(), /第二条追问/);
  const sourceLocation = await page.evaluate(() => window.conversationFixtureLocation);
  assert.equal(sourceLocation.sessionId, 'managed:workspace-preview');
  assert.equal(sourceLocation.projectId, 'fixture-project');
  assert.equal(sourceLocation.workspace, target('').workspace);
  assert.equal(sourceLocation.conversationAction, undefined, 'a return location preserves the source conversation without replaying a prior input request');
  checks.push('exact-second-request-turn-focus-and-session-draft');
  await second.getByRole('radio', { name: /发布前验证/ }).check();
  for (const styleId of ['himind', 'graphite', 'paper']) for (const colorMode of ['light', 'dark']) {
    await page.evaluate(async preferences => { await import('/src/appearance/bootstrap.ts'); const store = await import('/src/appearance/store.ts'); store.updateAppearance(preferences); }, { styleId, colorMode, density: 'comfortable' });
    assert.equal(await second.getByRole('radio', { name: /发布前验证/ }).isChecked(), true);
    assert.equal(await input.inputValue(), '定位时保留的会话草稿');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    await page.screenshot({ path: resolve(runtime.directory, `${styleId}-${colorMode}.png`) });
    matrix.push({ styleId, colorMode });
  }
  checks.push('six-request-surfaces-preserve-unsent-answer-and-draft');
  await open('request-already-resolved');
  await page.getByText('这项行动已处理或不再有效，已打开当前会话。', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-question-answered')), null);
  checks.push('expired-request-is-explicit-and-does-not-submit-another');
  await page.evaluate(() => sessionStorage.setItem('fixture-action-questions-unavailable', 'true'));
  await open('fixture-preview-question-second');
  await page.getByText('暂时无法确认该行动，仍可查看来源会话。', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => window.conversationFixtureLocation.sessionId), 'managed:workspace-preview');
  assert.equal(await page.locator('[data-native-request-id]').count(), 0);
  await page.evaluate(() => {
    sessionStorage.removeItem('fixture-action-questions-unavailable');
    window.dispatchEvent(new CustomEvent('fixture-conversation-changed', { detail: 'managed:workspace-preview' }));
  });
  await second.waitFor();
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-question-answered')), null);
  checks.push('unknown-source-is-not-expired-and-recovers-without-submission');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: true, coverage: 'real-conversation-components-fixture-questions-no-submissions', checks, matrix, errors }, null, 2));
  console.log(JSON.stringify({ passed: true, checks, evidence: runtime.directory }));
} catch (error) {
  await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {});
  writeFileSync(resolve(runtime.directory, 'failure.txt'), String(error) + '\n' + JSON.stringify({ checks, matrix, errors })); throw error;
} finally { await browser.close(); await server.close(); }
