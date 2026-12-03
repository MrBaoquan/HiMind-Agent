import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { writeFileSync, readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..'), runtime = createRuntime('secondary-surfaces', { shortTemporary: true });
const { chromium } = createRequire(import.meta.url)('playwright');
const sourcePaths = ['styles.css', 'src/themes/index.css', 'src/themes/craft.css', 'src/themes/styles/himind.css', 'src/themes/styles/graphite.css', 'src/themes/styles/paper.css', 'src/appearance/store.ts', 'src/components/ProductWorkspace.css', 'src/pages/HelpCenterPage.css', 'src/pages/HelpCenterPage.tsx', 'src/pages/ExtensionsPage.tsx', 'src/pages/ExtensionDevelopmentPage.tsx', 'src/pages/SchedulesPage.tsx', 'src/pages/WorkflowsPage.tsx', 'scripts/fixtures/desktop-ui.fixture.tsx', 'scripts/fixtures/help-center.tsx', 'scripts/check-secondary-theme-surfaces.browser.mjs'];
const hashes = () => Object.fromEntries(sourcePaths.map(path => [path, createHash('sha256').update(readFileSync(resolve(root, path))).digest('hex')]));
const before = hashes(), matrix = [], errors = [];
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react(), {
  name: 'secondary-help-fixture', configureServer(vite) { vite.middlewares.use('/theme-help', async (_request, response) => { response.setHeader('Content-Type', 'text/html'); response.end(await vite.transformIndexHtml('/theme-help', '<!doctype html><html lang="zh-CN"><head><meta name="viewport" content="width=device-width,initial-scale=1"></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/help-center.tsx"></script></body></html>')); }); },
}], server: { host: '127.0.0.1', port: 0 } }); await server.listen();
const browser = await chromium.launch({ headless: true, channel: 'msedge' });
const page = await browser.newPage({ viewport: { width: 1013, height: 680 }, reducedMotion: 'reduce' }); page.on('pageerror', error => errors.push(error.message));
const base = `http://127.0.0.1:${server.httpServer.address().port}`;
const surfaces = [
  ['workflow-runs', 'workflows'], ['schedules', 'schedules'], ['market', 'extensions'], ['development', 'development'], ['workflow-management', 'installed'], ['diagnostics', 'dashboard'], ['inbox', 'inbox'], ['projects', 'workspaces'], ['help', 'help'],
].filter(([name]) => !process.env.THEME_SURFACES || process.env.THEME_SURFACES.split(',').includes(name));
try {
  for (const [name, route] of surfaces) {
    if (name === 'help') await page.goto(`${base}/theme-help`, { waitUntil: 'domcontentloaded', timeout: 120000 });
    else await page.goto(`${base}/scripts/fixtures/desktop-ui.html?product-preview&page=${route}`, { waitUntil: 'domcontentloaded', timeout: 120000 });
    await page.evaluate(async () => { await import('/src/appearance/bootstrap.ts'); });
    if (name === 'help') { await page.getByRole('heading', { name: '帮助', exact: true }).waitFor(); await page.locator('.help-technical > summary').click(); }
    else await page.waitForFunction(() => Boolean(window.desktopFixture));
    for (const styleId of ['himind', 'graphite', 'paper']) for (const colorMode of ['light', 'dark']) {
      await page.evaluate(async value => (await import('/src/appearance/store.ts')).updateAppearance(value), { styleId, colorMode, density: 'compact' });
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      const facts = await page.evaluate(() => {
        const host = document.querySelector('.main-content') || document.querySelector('main');
        const canvas = document.createElement('canvas'); canvas.width = canvas.height = 1; const ctx = canvas.getContext('2d');
        const parse = value => { ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = value; ctx.fillRect(0, 0, 1, 1); const c = [...ctx.getImageData(0, 0, 1, 1).data]; c[3] /= 255; return c; };
        const cache = new WeakMap(), style = node => { if (!cache.has(node)) cache.set(node, getComputedStyle(node)); return cache.get(node); };
        const backgrounds = new WeakMap();
        const bg = node => { if (!node) return [255, 255, 255]; if (backgrounds.has(node)) return backgrounds.get(node); const c = parse(style(node).backgroundColor), p = bg(node.parentElement), result = c.slice(0, 3).map((v, i) => v * c[3] + p[i] * (1 - c[3])); backgrounds.set(node, result); return result; };
        const lum = c => c.slice(0, 3).map(v => { const x = v / 255; return x <= .04045 ? x / 12.92 : ((x + .055) / 1.055) ** 2.4; }).reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
        const ratio = (a, b) => (Math.max(a, b) + .05) / (Math.min(a, b) + .05);
        const text = [], failures = [], seen = new Set(); let disabledText = 0;
        const walker = document.createTreeWalker(host, NodeFilter.SHOW_TEXT);
        while (walker.nextNode()) {
          const node = walker.currentNode, element = node.parentElement, label = node.textContent.trim();
          if (!label || !element || element.closest('svg,script,style,[aria-hidden="true"]') || !element.checkVisibility({ checkVisibilityCSS: true, checkOpacity: true, contentVisibilityAuto: true })) continue;
          const range = document.createRange(); range.selectNode(node); const r = range.getBoundingClientRect(), s = style(element);
          if (!r.width || !r.height || r.bottom <= 0 || r.top >= innerHeight || r.right <= 0 || r.left >= innerWidth || s.visibility !== 'visible' || Number(s.opacity) === 0) continue;
          if (element.closest(':disabled,[aria-disabled="true"]')) { disabledText++; continue; }
          const background = bg(element), foreground = parse(s.color), a = lum(foreground.slice(0, 3).map((v, i) => v * foreground[3] + background[i] * (1 - foreground[3]))), b = lum(background), actual = ratio(a, b);
          const large = parseFloat(s.fontSize) >= 24 || parseFloat(s.fontSize) >= 18.66 && Number(s.fontWeight) >= 700, minimum = large ? 3 : 4.5;
          const key = `${element.className}|${s.color}|${background}|${minimum}`;
          const record = { label: label.slice(0, 96), tag: element.tagName, class: typeof element.className === 'string' ? element.className : '', color: s.color, background, ratio: actual, minimum, font: s.fontSize };
          if (!seen.has(key)) { text.push(record); seen.add(key); if (actual + .01 < minimum) failures.push(record); }
        }
        const controls = [...host.querySelectorAll('button, input, select, summary')].filter(node => { const r = node.getBoundingClientRect(); return r.width && r.height && r.bottom > 0 && r.top < innerHeight && r.left < innerWidth && r.right > 0 && style(node).visibility === 'visible'; }).map(node => { const r = node.getBoundingClientRect(); return { label: (node.getAttribute('aria-label') || node.textContent || '').trim().slice(0, 64), class: node.className, width: r.width, height: r.height, left: r.left, right: r.right }; });
        return { text, failures, disabledText, controls, documentOverflow: document.documentElement.scrollWidth > innerWidth, rootStyle: document.documentElement.dataset.visualStyle, rootMode: document.documentElement.dataset.colorMode };
      });
      await page.screenshot({ path: resolve(runtime.directory, `${name}-${styleId}-${colorMode}.png`) });
      matrix.push({ name, styleId, colorMode, ...facts });
      console.log(`${name}/${styleId}/${colorMode}: text=${facts.text.length}, contrastFailures=${facts.failures.length}, smallControls=${facts.controls.filter(item => item.height < 32 || item.width < 24).length}, overflow=${facts.documentOverflow}`);
    }
  }
  const after = hashes(), failures = matrix.flatMap(item => item.failures.map(failure => ({ surface: item.name, styleId: item.styleId, colorMode: item.colorMode, ...failure })));
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: !failures.length && !errors.length && matrix.every(item => !item.documentOverflow), coverage: 'production-components-rendered-with-fixture-owners-visible-viewport-text-audit-six-palettes-no-installed-runtime-or-live-provider', matrix, failures, errors, before, after }, null, 2));
  console.log(JSON.stringify({ evidence: runtime.directory, combinations: matrix.length, contrastFailures: failures.length, errors }));
  assert.deepEqual(after, before); assert.deepEqual(errors, []); assert.ok(matrix.every(item => !item.documentOverflow)); assert.equal(failures.length, 0, 'visible necessary text contrast audit has failures; see result.json');
} catch (error) { await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {}); writeFileSync(resolve(runtime.directory, 'failure.txt'), String(error)); throw error; }
finally { await browser.close(); await server.close(); }
