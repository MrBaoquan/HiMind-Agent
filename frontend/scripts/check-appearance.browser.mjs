import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { dirname, resolve } from 'node:path';
import { writeFileSync } from 'node:fs';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('appearance', { shortTemporary: true });
const require = createRequire(import.meta.url);
const { chromium } = process.env.PLAYWRIGHT_MODULE ? await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href) : require('playwright');
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, channel: 'msedge' });
const checks = [], matrix = [], errors = [];
const url = `http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/desktop-ui.html?product-preview&page=`;
const context = await browser.newContext({ viewport: { width: 980, height: 720 } });
const page = await context.newPage();
page.on('pageerror', error => errors.push(error.message));

function luminance(rgb) {
  const parts = rgb.match(/[\d.]+/g).slice(0, 3).map(Number).map(value => { const c = value / 255; return c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4; });
  return .2126 * parts[0] + .7152 * parts[1] + .0722 * parts[2];
}
function contrast(left, right) { const a = luminance(left), b = luminance(right); return (Math.max(a, b) + .05) / (Math.min(a, b) + .05); }
const palette = () => page.evaluate(() => {
  const probe = document.createElement('span'); document.body.append(probe);
  const colors = Object.fromEntries(['canvas', 'sidebar', 'panel', 'text', 'muted', 'control-border', 'accent', 'on-accent'].map(name => {
    probe.style.color = `var(--color-${name})`; return [name, getComputedStyle(probe).color];
  }));
  probe.remove();
  return { colors, background: getComputedStyle(document.querySelector('.settings-window-content')).backgroundColor,
    selectHeight: document.querySelector('[aria-label="信息密度"]').getBoundingClientRect().height,
    overflow: document.documentElement.scrollWidth > innerWidth,
    selectedRadius: getComputedStyle(document.querySelector('.appearance-style-option[aria-pressed="true"]')).borderRadius };
});

try {
  await page.addInitScript(() => {
    if (!localStorage.getItem('appearance-test-initialized')) {
      localStorage.setItem('himind.appearance.theme', 'dark'); localStorage.setItem('appearance-test-initialized', 'true');
    }
  });
  await page.goto(url + 'settings');
  await page.getByRole('button', { name: /^外观/ }).click();
  assert.equal(await page.getByLabel('界面主题', { exact: true }).inputValue(), 'dark');
  checks.push('legacy-dark-mode-migration');
  for (const [style, name, radius] of [['himind', 'HiMind', '8px'], ['graphite', 'Graphite 石墨', '4px'], ['paper', 'Paper 纸感', '12px']]) {
    await page.getByRole('button', { name: `使用 ${name} 风格`, exact: true }).click();
    for (const mode of ['light', 'dark']) for (const density of ['compact', 'comfortable']) {
      await page.getByLabel('界面主题', { exact: true }).selectOption(mode);
      await page.getByLabel('信息密度', { exact: true }).selectOption(density);
      const state = await palette();
      assert.equal(state.background, state.colors.canvas, `${style}/${mode}: actual surface follows its palette`);
      assert.equal(state.selectedRadius, radius);
      assert.ok(state.selectHeight >= (density === 'compact' ? 32 : 40));
      assert.equal(state.overflow, false);
      const ratios = [];
      for (const bg of ['canvas', 'sidebar', 'panel']) for (const fg of ['text', 'muted']) {
        const ratio = contrast(state.colors[fg], state.colors[bg]); ratios.push({ fg, bg, ratio });
        assert.ok(ratio >= 4.5, `${style}/${mode}: ${fg} on ${bg}=${ratio}`);
      }
      for (const bg of ['canvas', 'sidebar', 'panel']) assert.ok(contrast(state.colors['control-border'], state.colors[bg]) >= 3, `${style}/${mode}: control border on ${bg}`);
      assert.ok(contrast(state.colors['on-accent'], state.colors.accent) >= 4.5, `${style}/${mode}: accent label`);
      await page.screenshot({ path: resolve(runtime.directory, `${style}-${mode}-${density}.png`) });
      matrix.push({ style, mode, density, ...state, ratios });
    }
  }
  checks.push('twelve-real-settings-combinations-and-computed-contrast');
  await page.getByLabel('对话阅读字号').selectOption('18');
  const second = await context.newPage();
  await second.goto(url + 'tasks');
  assert.equal(await second.locator('html').getAttribute('data-visual-style'), 'paper');
  const mounts = await second.evaluate(() => window.desktopFixtureMounts);
  await page.getByRole('button', { name: '使用 Graphite 石墨 风格', exact: true }).click();
  await second.waitForFunction(() => document.documentElement.dataset.visualStyle === 'graphite');
  assert.equal(await second.evaluate(() => window.desktopFixtureMounts), mounts, 'appearance changes do not remount the work content');
  await page.reload(); await page.getByRole('button', { name: /^外观/ }).click();
  assert.equal(await page.getByLabel('对话阅读字号').inputValue(), '18');
  assert.equal(await page.locator('html').getAttribute('data-visual-style'), 'graphite');
  checks.push('cross-window-style-sync-persistence-and-stable-content');
  await page.emulateMedia({ colorScheme: 'dark' });
  await page.getByLabel('界面主题', { exact: true }).selectOption('system');
  const dark = await palette();
  await page.emulateMedia({ colorScheme: 'light' });
  const light = await palette();
  assert.notEqual(light.background, dark.background);
  checks.push('system-mode-reacts-without-losing-style');
  await page.setViewportSize({ width: 760, height: 520 });
  assert.equal((await palette()).overflow, false);
  await page.getByLabel('信息密度').selectOption('compact');
  await page.screenshot({ path: resolve(runtime.directory, 'minimum-settings.png') });
  checks.push('minimum-settings-window-controls-remain-reachable');
  await page.evaluate(() => { Storage.prototype.setItem = () => { throw new Error('test storage unavailable'); }; });
  await page.getByRole('button', { name: '使用 Paper 纸感 风格', exact: true }).click();
  await page.getByLabel('信息密度').selectOption('comfortable');
  assert.equal(await page.locator('html').getAttribute('data-visual-style'), 'paper');
  assert.equal(await page.locator('html').getAttribute('data-density'), 'comfortable');
  assert.match(await page.locator('.appearance-footer').innerText(), /暂时无法保存/);
  checks.push('storage-failure-retains-current-window-changes-and-feedback');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: true, checks, matrix, errors }, null, 2));
  console.log(JSON.stringify({ passed: true, checks, combinations: matrix.length, evidence: runtime.directory }));
} catch (error) {
  await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {});
  writeFileSync(resolve(runtime.directory, 'failure.txt'), String(error) + '\n' + JSON.stringify(errors));
  throw error;
} finally { await browser.close(); await server.close(); }
