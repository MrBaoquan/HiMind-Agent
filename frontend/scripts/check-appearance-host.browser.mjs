import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { writeFileSync } from 'node:fs';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('appearance-host', { shortTemporary: true });
const require = createRequire(import.meta.url);
const { chromium } = process.env.PLAYWRIGHT_MODULE ? await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href) : require('playwright');
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, channel: 'msedge' });
const context = await browser.newContext({ viewport: { width: 980, height: 720 } });
const checks = [], errors = [], pages = [];
let host = { schemaVersion: 2, styleId: 'himind', colorMode: 'light', density: 'compact', conversationFontSize: 16, revision: 0 };
let release, holdStarted, holdNext = false, failNext = false;
const broadcast = async value => Promise.all(pages.map(page => page.evaluate(value => window.dispatchEvent(new CustomEvent('test:appearance-host', { detail: value })), value)));
const change = (page, patch) => page.evaluate(patch => window.appearanceHostTest.update(patch), patch);
const state = page => page.evaluate(() => ({ style: document.documentElement.dataset.visualStyle, density: document.documentElement.dataset.density, font: document.documentElement.style.getPropertyValue('--conversation-font-size') }));
const settled = page => page.waitForFunction(() => !document.querySelector('.appearance-footer')?.textContent.includes('正在保存'));
try {
  for (let index = 0; index < 2; index++) {
    const page = await context.newPage();
    page.on('pageerror', error => errors.push(error.message));
    await page.exposeFunction('testHostLoad', () => ({ ...host }));
    await page.exposeFunction('testHostSave', async patch => {
      if (holdNext) { holdNext = false; await new Promise(resolve => { release = resolve; holdStarted(); }); }
      if (failNext) { failNext = false; throw new Error('Injected host write failure'); }
      host = { ...host, ...patch, revision: host.revision + 1 };
      await broadcast(host);
      return { ...host };
    });
    await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/desktop-ui.html?product-preview&page=settings`);
    await page.getByRole('button', { name: /^外观/ }).click();
    await page.evaluate(async () => {
      const appearance = await import('/src/appearance/store.ts');
      await appearance.attachAppearancePersistence({
        load: () => window.testHostLoad(), save: patch => window.testHostSave(patch),
        subscribe: async receive => {
          const listener = event => receive(event.detail);
          window.addEventListener('test:appearance-host', listener);
          return () => window.removeEventListener('test:appearance-host', listener);
        },
      });
      window.appearanceHostTest = { update: appearance.updateAppearance };
    });
    pages.push(page);
  }
  const [first, second] = pages;
  const firstSaveStarted = new Promise(resolve => { holdStarted = resolve; });
  holdNext = true;
  await change(first, { styleId: 'paper' });
  await firstSaveStarted;
  await first.waitForFunction(() => document.documentElement.dataset.visualStyle === 'paper');
  await change(second, { density: 'comfortable' });
  await first.waitForFunction(() => document.documentElement.dataset.density === 'comfortable');
  assert.equal((await state(first)).style, 'paper', 'host event preserves pending local fields');
  release();
  await second.waitForFunction(() => document.documentElement.dataset.visualStyle === 'paper');
  await settled(first); await settled(second);
  assert.deepEqual(await state(first), await state(second));
  checks.push('two-window-disjoint-edits-with-delayed-first-save-converge');
  await broadcast({ ...host, styleId: 'himind', density: 'compact', revision: 0 });
  assert.deepEqual(await state(first), { style: 'paper', density: 'comfortable', font: '16px' });
  checks.push('stale-host-revisions-ignored');
  failNext = true;
  await change(first, { styleId: 'graphite' });
  await first.locator('.appearance-footer').getByText(/保存失败/).waitFor();
  await change(second, { conversationFontSize: 18 });
  await first.waitForFunction(() => document.documentElement.style.getPropertyValue('--conversation-font-size') === '18px');
  assert.equal((await state(first)).style, 'graphite');
  await change(first, {});
  await second.waitForFunction(() => document.documentElement.dataset.visualStyle === 'graphite');
  await settled(first);
  assert.deepEqual(await state(first), { style: 'graphite', density: 'comfortable', font: '18px' });
  checks.push('failure-external-update-and-retry-preserve-unrelated-fields');
  failNext = true;
  await change(first, { styleId: 'paper' });
  await first.locator('.appearance-footer').getByText(/保存失败/).waitFor();
  await change(first, { styleId: 'himind' });
  await second.waitForFunction(() => document.documentElement.dataset.visualStyle === 'himind');
  await settled(first);
  assert.equal((await state(first)).style, 'himind');
  assert.equal(await first.locator('.appearance-footer').getByText(/保存失败/).count(), 0);
  checks.push('newer-same-field-success-supersedes-old-failure');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: true, coverage: 'browser-shared-host-adapter-contract-not-native-file-io', checks, host, errors }, null, 2));
  console.log(JSON.stringify({ passed: true, checks, evidence: runtime.directory }));
} catch (error) {
  writeFileSync(resolve(runtime.directory, 'failure.txt'), String(error) + '\n' + JSON.stringify({ checks, host, errors }));
  throw error;
} finally { release?.(); await browser.close(); await server.close(); }
