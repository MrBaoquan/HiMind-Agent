import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { writeFileSync, readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..'), runtime = createRuntime('theme-overlays', { shortTemporary: true });
const { chromium } = createRequire(import.meta.url)('playwright');
const paths = ['src/pages/WorkflowsPage.tsx', 'src/themes/index.css', 'src/themes/craft.css', 'src/components/ModalSurface.tsx', 'src/components/ModalSurface.css', 'scripts/fixtures/desktop-ui.fixture.tsx', 'scripts/check-theme-overlays.browser.mjs'];
paths.push('src/components/WorkflowSplitView.tsx','src/components/SecondarySidebarContext.tsx','src/components/SecondaryWorkspace.css','src/components/useModalFocus.ts','src/components/Shell.tsx');
const hashes = () => Object.fromEntries(paths.map(path => [path, createHash('sha256').update(readFileSync(resolve(root, path))).digest('hex')]));
const before = hashes(), checks = [], matrix = [], errors = [];
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()], server: { host: '127.0.0.1', port: 0 } }); await server.listen();
const browser = await chromium.launch({ headless: true, channel: 'msedge' }), page = await browser.newPage({ viewport: { width: 1013, height: 680 } }); page.on('pageerror', error => errors.push(error.message));
const manager = () => page.locator('dialog.workflow-preset-manager');
try {
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/desktop-ui.html?product-preview&page=workflows&theme-overlays`, { timeout: 120000, waitUntil: 'domcontentloaded' });
  await page.evaluate(async () => { await import('/src/appearance/bootstrap.ts'); });
  const trigger = page.getByRole('button', { name: '管理方案', exact: true }).first(); await trigger.click(); await manager().waitFor();
  assert.ok(await manager().evaluate(node => node.matches(':modal')));
  await manager().locator('.workflow-preset-manager-pick').filter({ hasText: '已有启动方案' }).click();
  await manager().getByRole('textbox', { name: '方案名称', exact: true }).fill('未保存的方案草稿与原参数');
  for (const styleId of ['himind', 'graphite', 'paper']) for (const colorMode of ['light', 'dark']) {
    await page.evaluate(async value => (await import('/src/appearance/store.ts')).updateAppearance(value), { styleId, colorMode, density: 'compact' });
    assert.equal(await manager().getByRole('textbox', { name: '方案名称', exact: true }).inputValue(), '未保存的方案草稿与原参数');
    const facts = await manager().evaluate(node => {
      const r = node.getBoundingClientRect(), canvas = document.createElement('canvas'); canvas.width = canvas.height = 1; const ctx = canvas.getContext('2d');
      const rgb = value => { ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = value; ctx.fillRect(0, 0, 1, 1); const n = [...ctx.getImageData(0, 0, 1, 1).data]; n[3] /= 255; return n; };
      const bg = element => { const c = rgb(getComputedStyle(element).backgroundColor), p = element.parentElement ? bg(element.parentElement) : [255, 255, 255]; return c.slice(0, 3).map((v, i) => v * c[3] + p[i] * (1 - c[3])); };
      const lum = c => c.slice(0, 3).map(v => { const x = v / 255; return x <= .04045 ? x / 12.92 : ((x + .055) / 1.055) ** 2.4; }).reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
      const contrasts = [...node.querySelectorAll('h2, .workflow-preset-name > span, .workflow-preset-manager-pick strong, input, .pill')].filter(element => element.getClientRects().length).map(element => { const a = lum(rgb(getComputedStyle(element).color)), b = lum(bg(element)); return { label: element.textContent || element.getAttribute('aria-label'), ratio: (Math.max(a, b) + .05) / (Math.min(a, b) + .05) }; });
      const controls = [...node.querySelectorAll('button,input,select')].filter(element => element.getClientRects().length).map(element => { const c = element.getBoundingClientRect(); return { label: element.getAttribute('aria-label') || element.textContent, width: c.width, height: c.height }; });
      return { x: r.x, right: r.right, y: r.y, bottom: r.bottom, contrasts, controls, background: getComputedStyle(node).backgroundColor };
    });
    assert.ok(facts.x >= 0 && facts.right <= 1013 && facts.y >= 0 && facts.bottom <= 680, JSON.stringify(facts));
    assert.ok(facts.contrasts.every(item => item.ratio >= 4.5), JSON.stringify({ styleId, colorMode, facts }));
    assert.ok(facts.controls.every(item => item.width >= 32 && item.height >= 32), JSON.stringify(facts.controls));
    const pin = manager().locator('.workflow-preset-manager-pin').first(); await pin.hover();
    const pinContrast = await pin.evaluate(node => { const values = value => value.match(/[\d.]+/g).slice(0, 3).map(Number); const luminance = value => values(value).map(v => { const x = v / 255; return x <= .04045 ? x / 12.92 : ((x + .055) / 1.055) ** 2.4; }).reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0); const s = getComputedStyle(node), a = luminance(s.color), b = luminance(s.backgroundColor); return (Math.max(a, b) + .05) / (Math.min(a, b) + .05); });
    assert.ok(pinContrast >= 3, `pin hover ${styleId}/${colorMode}: ${pinContrast}`); facts.pinHoverContrast = pinContrast;
    await page.mouse.move(0, 0);
    await page.screenshot({ path: resolve(runtime.directory, `${styleId}-${colorMode}.png`) }); matrix.push({ styleId, colorMode, ...facts });
  }
  for (const key of ['Tab', 'Shift+Tab', ...Array(12).fill('Tab')]) { await page.keyboard.press(key); assert.ok(await page.evaluate(() => document.activeElement?.closest('dialog:modal')?.classList.contains('workflow-preset-manager'))); }
  const remove = manager().getByRole('button', { name: '删除', exact: true }); await remove.click();
  const confirm = page.locator('dialog.workflow-confirm-modal'); await confirm.waitFor(); assert.equal(await page.locator('dialog:modal').count(), 2);
  await page.keyboard.press('Escape'); await confirm.waitFor({ state: 'detached' }); assert.equal(await remove.evaluate(node => node === document.activeElement), true); assert.ok(await manager().evaluate(node => node.matches(':modal')));
  assert.equal(await manager().getByRole('textbox', { name: '方案名称', exact: true }).inputValue(), '未保存的方案草稿与原参数');
  await page.keyboard.press('Escape'); await manager().waitFor({ state: 'detached' }); assert.equal(await trigger.evaluate(node => node === document.activeElement), true);
  await trigger.click(); await manager().waitFor();
  checks.push('six-theme-native-manager-retains-draft-actual-contrast-32px-controls-and-nested-confirm-escape-focus');
  await page.setViewportSize({ width: 360, height: 680 }); const narrow = await manager().boundingBox(); assert.ok(narrow.x >= 0 && narrow.x + narrow.width <= 360 && narrow.y >= 0 && narrow.y + narrow.height <= 680); assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false); await page.screenshot({ path: resolve(runtime.directory, 'manager-360.png') });
  await page.keyboard.press('Escape'); await manager().waitFor({ state: 'detached' }); assert.ok(await page.evaluate(() => Boolean(document.activeElement?.closest('.workflow-page')) && document.activeElement.getClientRects().length > 0));
  await page.emulateMedia({ reducedMotion: 'reduce' }); assert.equal(await page.evaluate(() => getComputedStyle(document.activeElement).transform), 'none');
  checks.push('narrow-manager-fits-native-top-layer-returns-source-focus-and-reduced-motion');
  assert.deepEqual(errors, []); const after = hashes(); assert.deepEqual(after, before);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: true, coverage: 'real-workflow-preset-and-nested-confirm-components-fixture-owner-no-save-delete-start-or-native-provider-executed', checks, matrix, errors, before, after }, null, 2)); console.log(JSON.stringify({ passed: true, checks, evidence: runtime.directory }));
} catch (error) { await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {}); writeFileSync(resolve(runtime.directory, 'failure.txt'), String(error) + '\n' + JSON.stringify({ checks, matrix, errors })); throw error; }
finally { await browser.close(); await server.close(); }
