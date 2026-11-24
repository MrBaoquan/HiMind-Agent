import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.HARNESS_MODEL_EVIDENCE || resolve(root, '../target/conversation-ui/harness-model/browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false, plugins: [react(), { name: 'harness-model-fixture', configureServer(vite) { vite.middlewares.use('/__harness-model', async (_request, response) => { response.setHeader('Content-Type', 'text/html'); response.end(await vite.transformIndexHtml('/__harness-model', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/harness-model-settings.tsx"></script></body></html>')); }); } }], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_EXECUTABLE || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe' });
const cases = [];
const geometry = [];
const errors = [];
const url = `http://127.0.0.1:${server.httpServer.address().port}/__harness-model`;
async function open(suffix = '') {
  const page = await browser.newPage({ viewport: { width: 1013, height: 675 } });
  page.on('pageerror', error => errors.push(error.message));
  await page.addInitScript(() => {
    window.storageCalls = [];
    for (const method of ['getItem', 'setItem', 'removeItem']) {
      const original = Storage.prototype[method];
      Storage.prototype[method] = function (...args) { window.storageCalls.push({ method, key: args[0] }); return original.apply(this, args); };
    }
  });
  await page.goto(url + suffix);
  await page.getByRole('button', { name: '刷新设置', exact: true }).waitFor();
  await page.waitForFunction(() => !document.querySelector('.workspace-conversation-settings-toolbar button').disabled);
  return page;
}
const writes = page => page.evaluate(() => window.modelFixture.calls.filter(call => call.operation === 'setModel'));
const choice = page => page.getByRole('combobox', { name: '当前对话模型', exact: true });
const apply = page => page.getByRole('button', { name: '应用模型', exact: true });
try {
  const page = await open();
  await choice(page).waitFor();
  assert.equal(await choice(page).inputValue(), 'service:api');
  assert.equal(await apply(page).isDisabled(), true);
  assert.deepEqual(await writes(page), []);
  await choice(page).selectOption('account:official');
  assert.deepEqual(await writes(page), []);
  assert.equal(await apply(page).isEnabled(), true);
  await page.getByText('执行器能做什么', { exact: true }).click();
  await page.getByText(/当前工作区只读；不允许写文件或执行命令，未启用图片附件。/).waitFor();
  await page.getByText('执行器能做什么', { exact: true }).click();
  await page.locator('.workspace-conversation-settings').evaluate(element => { element.scrollTop = 0; });
  const initialControls = await apply(page).evaluate(element => {
    const panel = element.closest('.workspace-conversation-settings').getBoundingClientRect();
    const rect = element.getBoundingClientRect();
    return { inside: rect.top >= panel.top && rect.bottom <= panel.bottom, hit: element.contains(document.elementFromPoint((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2)) };
  });
  assert.ok(initialControls.inside && initialControls.hit, 'model apply is visible and hit-testable without scrolling the compact settings');
  await page.screenshot({ path: resolve(evidence, 'explicit-model-selection-1013x675.png') });
  await apply(page).focus();
  await page.keyboard.press('Enter');
  await page.getByRole('status').filter({ hasText: '已应用模型：DeepSeek 官方账号' }).waitFor();
  assert.equal((await writes(page)).length, 1);
  assert.equal(await choice(page).inputValue(), 'account:official');
  assert.equal(await apply(page).isDisabled(), true);
  assert.equal(await page.getByRole('textbox', { name: '消息', exact: true }).inputValue(), '保留的草稿');
  assert.deepEqual(await page.evaluate(() => window.storageCalls), []);
  cases.push('opening-and-selection-never-write', 'unchanged-current-model-cannot-apply', 'explicit-account-source-applies-once-and-echoes', 'harness-is-read-only', 'model-selection-does-not-touch-browser-storage-or-draft');

  for (const [width, height] of [[360, 768], [768, 800], [1013, 675], [1024, 768], [1376, 862], [1440, 900]]) {
    await page.setViewportSize({ width, height });
    await choice(page).scrollIntoViewIfNeeded();
    const measurement = await choice(page).evaluate(element => {
      const select = element.getBoundingClientRect();
      const form = element.closest('form').getBoundingClientRect();
      const panel = element.closest('.workspace-conversation-settings').getBoundingClientRect();
      const button = element.closest('fieldset').querySelector('button').getBoundingClientRect();
      return { select: { left: select.left, right: select.right, top: select.top, bottom: select.bottom }, button: { top: button.top, bottom: button.bottom }, form: { left: form.left, right: form.right }, panel: { left: panel.left, right: panel.right, top: panel.top, bottom: panel.bottom }, overflow: document.documentElement.scrollWidth > innerWidth };
    });
    assert.ok(measurement.select.left >= measurement.panel.left && measurement.select.right <= measurement.panel.right + 1);
    assert.ok(measurement.select.top >= measurement.panel.top && measurement.select.bottom <= measurement.panel.bottom + 1);
    assert.ok(measurement.button.top >= measurement.panel.top && measurement.button.bottom <= measurement.panel.bottom + 1);
    assert.equal(measurement.overflow, false);
    geometry.push({ width, height, ...measurement });
    await page.screenshot({ path: resolve(evidence, `model-applied-${width}x${height}.png`) });
  }
  cases.push('model-controls-fit-six-window-sizes');
  await page.close();

  for (const mode of ['failed', 'mismatched-model', 'mismatched-session', 'mismatched-provider']) {
    const failure = await open();
    await choice(failure).selectOption('account:official');
    await failure.evaluate(value => window.modelFixture.mode(value), mode);
    await apply(failure).click();
    await failure.getByRole('alert').filter({ hasText: '当前选择已保留' }).waitFor();
    assert.equal(await choice(failure).inputValue(), 'account:official');
    assert.equal(await apply(failure).isEnabled(), true);
    assert.equal(await failure.getByRole('status').filter({ hasText: '已应用模型' }).count(), 0);
    assert.equal((await writes(failure)).length, 1);
    if (mode === 'failed') await failure.screenshot({ path: resolve(evidence, 'model-apply-error-1013x675.png') });
    if (mode === 'failed') {
      await failure.getByRole('button', { name: '刷新设置', exact: true }).click();
      await choice(failure).waitFor();
      assert.equal(await choice(failure).inputValue(), 'account:official');
      assert.equal((await writes(failure)).length, 1);
    }
    await failure.close();
    cases.push(`reject-${mode}-without-losing-choice`);
  }

  const pending = await open();
  await choice(pending).selectOption('account:official');
  await pending.evaluate(() => window.modelFixture.mode('pending'));
  await apply(pending).click();
  await pending.getByRole('button', { name: '正在应用', exact: true }).waitFor();
  assert.equal(await choice(pending).isDisabled(), true);
  assert.equal(await pending.getByRole('button', { name: '刷新设置', exact: true }).isDisabled(), true);
  await pending.evaluate(() => window.modelFixture.switchSession());
  await pending.getByText('harness-session-two', { exact: true }).waitFor();
  await choice(pending).waitFor();
  await pending.waitForFunction(() => !document.querySelector('select').disabled);
  assert.equal(await choice(pending).inputValue(), 'service:api');
  await pending.evaluate(() => window.modelFixture.settle());
  await pending.waitForTimeout(75);
  assert.equal(await choice(pending).inputValue(), 'service:api');
  assert.equal(await pending.getByRole('status').filter({ hasText: '已应用模型' }).count(), 0);
  cases.push('busy-blocks-duplicate-apply-and-refresh', 'late-model-result-cannot-cross-sessions');
  await pending.close();

  const unknown = await open('?unknown-current=1');
  assert.equal(await choice(unknown).inputValue(), '');
  assert.equal(await apply(unknown).isDisabled(), true);
  assert.deepEqual(await writes(unknown), []);
  cases.push('unknown-current-does-not-auto-select-first-source');
  await unknown.close();

  for (const suffix of ['?no-models=1', '?read-only=1', '?codex=1', '?fail-settings=1']) {
    const unavailable = await open(suffix);
    assert.equal(await choice(unavailable).count(), 0);
    assert.deepEqual(await writes(unavailable), []);
    if (suffix.includes('no-models')) {
      await unavailable.getByText('执行器暂未提供可选模型，可刷新设置后重试。', { exact: true }).waitFor();
      await unavailable.screenshot({ path: resolve(evidence, 'model-options-empty-1013x675.png') });
    }
    await unavailable.close();
    cases.push(`no-selector-${suffix.slice(1)}`);
  }
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', cases, geometry, errors }, null, 2));
  process.stdout.write(JSON.stringify({ passed: true, cases: cases.length, evidence }) + '\n');
} finally {
  await browser.close();
  await server.close();
}
