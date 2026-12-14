import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { writeFileSync, readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..'), runtime = createRuntime('capability-catalog', { shortTemporary: true });
const require = createRequire(import.meta.url), { chromium } = process.env.PLAYWRIGHT_MODULE ? await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href) : require('playwright');
const paths = ['src/capabilities/model.ts', 'src/capabilities/useCapabilityCatalog.ts', 'src/pages/CapabilityLibraryPage.tsx', 'src/pages/CapabilityLibraryPage.css', 'src/pages/InstalledPage.tsx', 'src/search/model.ts', 'src/components/GlobalSearch.tsx', 'src/main.tsx', 'styles.css', 'scripts/fixtures/capability-catalog.tsx', 'scripts/fixtures/capability-data.ts', 'scripts/check-capability-catalog.browser.mjs'];
const identities = () => Object.fromEntries(paths.map(path => [path, createHash('sha256').update(readFileSync(resolve(root, path))).digest('hex')]));
const before = identities(), checks = [], matrix = [], errors = [];
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()], server: { host: '127.0.0.1', port: 0 } });
await server.listen(); const browser = await chromium.launch({ headless: true, channel: 'msedge' }), page = await browser.newPage({ viewport: { width: 1013, height: 680 } });
page.on('pageerror', error => errors.push(error.message));
const fixture = `http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/capability-catalog.html`;
const filter = name => page.getByRole('combobox', { name, exact: true });
const ready = () => page.waitForFunction(() => window.capabilityFixture && !window.capabilityFixture.loading);
try {
  await page.goto(fixture, { waitUntil: 'domcontentloaded', timeout: 120000 }); await ready();
  const opaqueId = 'a'.repeat(64);
  await page.evaluate(id => {
    const capabilityFixture = window.capabilityFixture;
    const plugins = capabilityFixture.initialInput.plugins.map((item, index) => {
      if (index >= 12) return item;
      const pluginId = index === 0 ? id : (index + 1).toString(16).padStart(2, '0').repeat(32);
      return { ...item, id: pluginId, name: pluginId, version: index % 2 ? '' : item.version };
    });
    capabilityFixture.initialInput = { ...capabilityFixture.initialInput, plugins };
    capabilityFixture.setInput(capabilityFixture.initialInput);
  }, opaqueId);
  await ready();
  const facts = await page.evaluate(() => ({ count: window.capabilityFixture.items.length, kinds: [...new Set(window.capabilityFixture.items.map(item => item.kind))], stats: window.capabilityFixture.stats }));
  assert.equal(facts.count, 96, 'the full audited directory remains paginated and readable');
  assert.equal(facts.kinds.length, 8); assert.equal(facts.stats.rules, 1); assert.equal(facts.stats.assets, 1); assert.equal(facts.stats.writes, 0);
  assert.deepEqual(facts.stats.requests[0], { operation: 'list', input: { installed_only: true } });
  await page.getByRole('searchbox', { name: '搜索能力库', exact: true }).fill(opaqueId);
  const opaqueRow = page.locator(`[data-capability-key]`).filter({ hasText: '插件 · aaaaaaaa' });
  await opaqueRow.waitFor();
  assert.equal(await opaqueRow.locator('strong').innerText(), '插件 · aaaaaaaa');
  assert.equal(await opaqueRow.getByRole('button', { name: '复制 ID', exact: true }).isVisible(), true);
  await opaqueRow.getByRole('button', { name: '复制 ID', exact: true }).click();
  await opaqueRow.getByRole('button', { name: '已复制', exact: true }).waitFor();
  await page.getByRole('searchbox', { name: '搜索能力库', exact: true }).fill('');
  await page.evaluate(() => window.capabilityFixture.setInput(window.capabilityFixture.initialInput));
  await ready();
  async function assertReadablePage(expectedCount) {
    const visible = await page.evaluate(() => ({
      names: [...document.querySelectorAll('.capability-library-primary strong')].map(item => item.textContent || ''),
      metadata: [...document.querySelectorAll('.capability-library-primary small')].map(item => item.textContent || ''),
    }));
    assert.equal(visible.names.length, expectedCount);
    assert.equal(visible.names.some(name => /^[a-f0-9]{48,}$/i.test(name)), false);
    assert.equal(visible.names.some(name => /v--|null B|missing field storage/.test(name)), false);
    assert.equal(visible.metadata.some(text => /v--|null B|missing field storage/.test(text)), false);
  }
  await assertReadablePage(50);
  await page.screenshot({ path: resolve(runtime.directory, 'capability-96-page-1.png') });
  await page.getByRole('button', { name: '下一页', exact: true }).click();
  await page.getByText('第 2 / 2 页', { exact: true }).waitFor();
  await assertReadablePage(46);
  await page.screenshot({ path: resolve(runtime.directory, 'capability-96-page-2.png') });
  await page.getByRole('button', { name: '上一页', exact: true }).click();
  await page.getByText('第 1 / 2 页', { exact: true }).waitFor();
  checks.push('all-96-records-have-human-readable-titles-and-version-fallbacks;opaque-ids-remain-copyable');
  for (const kind of ['plugin', 'skill', 'workflow', 'expert', 'instruction', 'asset_pack', 'mcp', 'unknown']) { await filter('能力类型').selectOption(kind); assert.ok(await page.locator('.capability-library-list article').count() > 0, kind); }
  await filter('能力类型').selectOption('plugin'); await filter('能力状态').selectOption('disabled');
  await page.getByRole('button', { name: /交付插件 002/ }).waitFor(); await filter('能力状态').selectOption('attention'); assert.equal(await page.locator('.capability-library-list article').count(), 1);
  await filter('能力状态').selectOption(''); await filter('能力来源').selectOption('development'); assert.equal(await page.locator('.capability-library-list article').count(), 1);
  await filter('能力来源').selectOption(''); await filter('能力类型').selectOption('');
  await page.locator('.main-content').evaluate(node => { node.scrollTop = 600; });
  await page.waitForFunction(() => {
    const main = document.querySelector('.main-content');
    const filters = document.querySelector('.capability-library-filters');
    return main.scrollTop >= 500
      && filters.getBoundingClientRect().top - main.getBoundingClientRect().top <= 24;
  });
  const stickyFilters = await page.evaluate(() => {
    const main = document.querySelector('.main-content').getBoundingClientRect();
    const scrollRegion = document.querySelector('.main-content');
    const filters = document.querySelector('.capability-library-filters');
    return {
      position: getComputedStyle(filters).position,
      top: filters.getBoundingClientRect().top,
      mainTop: main.top,
      scrollTop: scrollRegion.scrollTop,
      scrollHeight: scrollRegion.scrollHeight,
      clientHeight: scrollRegion.clientHeight,
      overflowY: getComputedStyle(scrollRegion).overflowY,
      documentScrollTop: document.scrollingElement?.scrollTop,
    };
  });
  console.log('Capability filters geometry:', JSON.stringify(stickyFilters));
  assert.equal(stickyFilters.position, 'sticky'); assert.ok(stickyFilters.top >= stickyFilters.mainTop && stickyFilters.top - stickyFilters.mainTop <= 24, JSON.stringify(stickyFilters));
  await page.locator('.main-content').evaluate(node => { node.scrollTop = 0; });
  checks.push('all-real-types-unknown-policy-source-independent-status-and-source-filters-read-only-acquisition');

  await page.getByRole('button', { name: '下一页', exact: true }).click(); await page.getByText('第 2 / 2 页', { exact: true }).waitFor();
  const row = page.locator('.capability-library-primary').first(); await row.scrollIntoViewIfNeeded();
  const key = await row.getAttribute('data-work-id'), scroll = await page.locator('.main-content').evaluate(node => node.scrollTop);
  await row.click(); await page.getByRole('button', { name: '返回能力库', exact: true }).waitFor();
  const target = await page.evaluate(() => window.capabilityFixture.route); assert.equal(target.capabilityView, 'manage'); assert.ok(target.assetId && target.assetVersion && target.assetSource);
  await page.locator('.capability-source-request').waitFor();
  await page.getByRole('button', { name: '返回能力库', exact: true }).click(); await ready();
  await page.getByText('第 2 / 2 页', { exact: true }).waitFor(); await page.waitForFunction(id => document.activeElement?.getAttribute('data-work-id') === id, key);
  assert.ok(Math.abs((await page.locator('.main-content').evaluate(node => node.scrollTop)) - scroll) < 3);
  checks.push('original-management-adapter-retains-id-version-source-and-library-page-scroll-focus');

  await page.getByRole('button', { name: '全局查找', exact: true }).click();
  const search = page.getByRole('combobox', { name: '搜索工作、项目、交付物、能力和设置', exact: true });
  await search.fill('mcp-delivery'); const result = page.getByRole('option', { name: /交付 MCP/ }); await result.waitFor(); await result.click();
  await page.getByRole('heading', { name: 'MCP 工具管理', exact: true }).waitFor();
  assert.equal(await page.evaluate(() => window.capabilityFixture.route.assetId), 'mcp-delivery');
  await page.getByRole('button', { name: '返回能力库', exact: true }).click(); await ready();
  await page.getByRole('searchbox', { name: '搜索能力库', exact: true }).fill('rule.delivery');
  await page.getByRole('button', { name: /交付规则/ }).waitFor();
  await page.evaluate(() => { window.capabilityFixture.controls.failRules = true; window.capabilityFixture.setOwnerError('插件目录读取失败，保留上次记录。'); });
  await page.getByRole('button', { name: '更新目录', exact: true }).click(); await ready();
  await page.getByText(/项目规则读取失败，保留上次元数据/).waitFor(); assert.ok((await page.getByRole('button', { name: /交付规则/ }).textContent()).includes('上次记录'));
  await page.evaluate(() => { window.capabilityFixture.controls.failRules = false; window.capabilityFixture.controls.malformedAssets = true; window.capabilityFixture.setOwnerError(''); });
  await page.getByRole('button', { name: '更新目录', exact: true }).click(); await ready(); await page.getByText(/素材目录读取失败/).waitFor();
  assert.ok(await page.evaluate(() => window.capabilityFixture.items.some(item => item.kind === 'asset_pack' && item.stale)));
  await page.evaluate(() => { window.capabilityFixture.controls.malformedAssets = false; }); await page.getByRole('button', { name: '更新目录', exact: true }).click(); await ready();
  assert.equal(await page.evaluate(() => window.capabilityFixture.issues.length), 0);
  const safe = await page.evaluate(() => JSON.stringify(window.capabilityFixture.items)); assert.ok(!safe.includes('SECRET_'));
  checks.push('global-search-mcp-owner-route-rule-and-asset-failure-retention-malformed-recovery-and-safe-metadata');

  await page.getByRole('searchbox', { name: '搜索能力库', exact: true }).fill(''); await filter('能力类型').selectOption('mcp');
  for (const styleId of ['himind', 'graphite', 'paper']) for (const colorMode of ['light', 'dark']) for (const density of ['compact', 'comfortable']) {
    await page.evaluate(async value => (await import('/src/appearance/store.ts')).updateAppearance(value), { styleId, colorMode, density });
    const geometry = await page.evaluate(() => {
      const box = document.querySelector('.capability-library-page').getBoundingClientRect();
      const controls = [...document.querySelectorAll('.capability-library-page button, .capability-library-page select, .capability-library-page input')].filter(node => node.getClientRects().length).map(node => { const rect = (node.matches('input') ? node.closest('label') : node).getBoundingClientRect(); return { label: node.getAttribute('aria-label') || node.textContent, width: rect.width, height: rect.height }; });
      const rgb = value => { const n = value.match(/[\d.]+/g)?.map(Number) || [0, 0, 0]; return [...n.slice(0, 3), n[3] ?? 1]; };
      const bg = node => { const c = rgb(getComputedStyle(node).backgroundColor), p = node.parentElement ? bg(node.parentElement) : [255, 255, 255]; return c.slice(0, 3).map((v, i) => v * c[3] + p[i] * (1 - c[3])); };
      const lum = c => c.slice(0, 3).map(v => { const x = v / 255; return x <= .04045 ? x / 12.92 : ((x + .055) / 1.055) ** 2.4; }).reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
      const contrasts = ['.capability-library-intro', '.capability-library-primary strong', '.capability-library-primary small', '.capability-library-state'].map(selector => { const n = document.querySelector(selector), a = lum(rgb(getComputedStyle(n).color)), b = lum(bg(n)); return { selector, ratio: (Math.max(a, b) + .05) / (Math.min(a, b) + .05) }; });
      return { box: { x: box.x, width: box.width }, controls, contrasts, overflow: document.documentElement.scrollWidth > innerWidth };
    });
    assert.ok(!geometry.overflow); assert.ok(geometry.controls.every(item => item.height >= 32), JSON.stringify(geometry.controls)); assert.ok(geometry.contrasts.every(item => item.ratio >= 4.5), `${styleId}/${colorMode}: ${JSON.stringify(geometry.contrasts)}`);
    await page.screenshot({ path: resolve(runtime.directory, `${styleId}-${colorMode}-${density}.png`) }); matrix.push({ styleId, colorMode, density, ...geometry });
  }
  await page.setViewportSize({ width: 360, height: 680 }); await filter('能力类型').selectOption('plugin'); await page.getByRole('searchbox', { name: '搜索能力库', exact: true }).fill('plugin-003');
  const narrow = await page.locator('.capability-library-page').boundingBox(); assert.ok(narrow.x >= 0 && narrow.x + narrow.width <= 360, JSON.stringify(narrow));
  const visibleControls = await page.locator('.capability-library-page button, .capability-library-page select').evaluateAll(nodes => nodes.filter(node => node.getClientRects().length).map(node => { const r = node.getBoundingClientRect(); return { text: node.textContent, left: r.left, right: r.right }; }));
  assert.ok(visibleControls.every(node => node.left >= 0 && node.right <= 360), JSON.stringify(visibleControls));
  assert.equal(await page.locator('.capability-library-primary small').last().evaluate(node => node.scrollWidth > node.clientWidth), false, 'full long description must wrap within the row');
  assert.ok((await page.locator('.capability-library-primary > span').first().boundingBox()).width >= 200, 'narrow metadata must use a readable full row');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false); await page.screenshot({ path: resolve(runtime.directory, 'narrow-long-content.png'), fullPage: true });
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.deepEqual(errors, []); assert.equal(await page.evaluate(() => window.capabilityFixture.stats.writes), 0);
  checks.push('twelve-appearance-combinations-actual-contrast-32px-controls-and-360-long-content-fit');
  const after = identities(); assert.deepEqual(after, before, 'verified inputs must not change during browser checks');
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: true, coverage: 'real-library-hook-shell-original-installed-adapter-global-search-components-with-read-only-source-fixture-not-native-installed-managers', checks, matrix, before, after, errors }, null, 2));
  console.log(JSON.stringify({ passed: true, checks, evidence: runtime.directory }));
} catch (error) { await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {}); writeFileSync(resolve(runtime.directory, 'failure.txt'), String(error) + '\n' + JSON.stringify({ checks, matrix, errors })); throw error; }
finally { await browser.close(); await server.close(); }
