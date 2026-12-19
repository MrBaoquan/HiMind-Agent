import assert from 'node:assert/strict';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('shell-actions', { shortTemporary: true });
const evidence = process.env.SHELL_ACTIONS_EVIDENCE || runtime.directory;
const inputs = ['src/components/HiMindBrand.tsx','public/brand/himind-app-18.svg','public/brand/himind-app.svg','public/brand/himind-wordmark.svg','src/components/Shell.tsx','src/components/ActionMenu.tsx','src/components/useModalFocus.ts','src/components/ProductWorkspace.css','src/components/ConversationShell.css','src/components/SecondaryWorkspace.css','styles.css','src/navigation.ts','src/components/GlobalNavigationRail.tsx','src/components/PluginApplicationIcon.ts','src/pages/PluginApplicationsPage.tsx','src/pluginApplicationPreferences.ts','scripts/fixtures/shell-actions.tsx','scripts/fixtures/desktop-ui.fixture.tsx','scripts/check-shell-actions.browser.mjs','package-lock.json'];
const hashes = () => Object.fromEntries(inputs.map(path => [path, createHash('sha256').update(readFileSync(resolve(root,path))).digest('hex')]));
const before = hashes();
const started = Date.now();
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false, plugins: [react(), {
  name: 'shell-actions-fixture', configureServer(vite) { vite.middlewares.use('/__shell', async (_request, response) => {
    response.setHeader('Content-Type', 'text/html');
    response.end(await vite.transformIndexHtml('/__shell', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/shell-actions.tsx"></script></body></html>'));
  }); },
}], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const errors = [], checks = [], geometry = [];
const url = `http://127.0.0.1:${server.httpServer.address().port}/__shell`;
const checkToggleCenter = async page => {
  const rect = async selector => page.locator(selector).first().boundingBox();
  const toggle = await rect('.app-sidebar-toggle'), icon = await rect('.app-sidebar-toggle svg');
  const rail = await rect('.global-navigation-rail'), bar = await rect('.app-menu-bar');
  const x = box => box.x + box.width / 2, y = box => box.y + box.height / 2;
  assert.ok(Math.abs(x(icon)-x(toggle)) <= 0.5 && Math.abs(y(icon)-y(toggle)) <= 0.5, 'toggle icon centers inside its hit area');
  assert.ok(Math.abs(x(toggle)-x(rail)) <= 0.5, 'titlebar toggle shares global rail center line');
  assert.ok(Math.abs(y(toggle)-y(bar)) <= 0.5, 'toggle centers vertically in titlebar');
  assert.equal(toggle.width, 40); assert.equal(toggle.height, 40);
  return { toggle, icon, rail, bar };
};
try {
  for (const width of [1280, 1024, 900, 680, 360, 320]) {
    const page = await browser.newPage({ viewport: { width, height: 820 } });
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(url, { timeout: 120000 });
    const help = page.getByRole('button', { name: '帮助中心', exact: true });
    const tasks = page.locator('.app-status-chip');
    await help.waitFor();
    const idle = await help.boundingBox();
    assert.equal(await tasks.locator('.busy-indicator').count(), 0);
    assert.match(await tasks.getAttribute('title'), /当前没有执行中的任务/);
    for (const [button, label] of [['启动一项', '样例运行'], ['启动多项', '12 个运行中'], ['工作台任务', '执行中']]) {
      await page.getByRole('button', { name: button, exact: true }).click();
      await page.waitForFunction(label => document.querySelector('.app-status-chip')?.getAttribute('aria-label')?.includes(label), label);
      assert.equal(await tasks.locator('svg.lucide-activity').count(), 1, 'task identity remains visible');
      assert.equal(await tasks.locator('.busy-indicator').count(), 1);
      const box = await help.boundingBox();
      assert.ok(Math.abs(box.x - idle.x) <= 1, 'help must not move when task state changes');
      assert.equal(await page.locator('.current-task-strip').count(), 0);
      if (button === '启动一项') {
        await tasks.click();
        await page.getByRole('heading', { name: 'workflows', exact: true }).waitFor();
        assert.equal(await page.getByLabel('调用结果').textContent(), 'fixture-run');
      }
    }
    const metrics = await page.evaluate(() => {
      const selectors = ['.app-menu-bar', '.app-menu-drag-space', '.app-title-actions', '.app-status-chip', '.app-help-button', '.app-window-controls'];
      return Object.fromEntries(selectors.map(selector => {
        const element = document.querySelector(selector), box = element.getBoundingClientRect(), style = getComputedStyle(element);
        return [selector, { left: box.left, right: box.right, top: box.top, bottom: box.bottom, width: box.width, height: box.height,
          paddingLeft: style.paddingLeft, paddingRight: style.paddingRight, gap: style.gap }];
      }));
    });
    const b = metrics['.app-help-button'], t = metrics['.app-status-chip'], c = metrics['.app-window-controls'];
    const minTarget = width <= 420 ? 32 : 40;
    assert.ok(b.width >= minTarget && b.height >= minTarget && t.width >= minTarget && t.height >= minTarget);
    assert.ok(Math.abs(b.top - t.top) <= 1 && Math.abs(b.bottom - t.bottom) <= 1);
    assert.ok(b.left >= t.right + (width <= 420 ? 0 : 4) && c.left >= b.right + (width <= 420 ? 0 : 8) && c.right <= width, JSON.stringify(metrics));
    geometry.push({ width, metrics, toggleAlignment: await checkToggleCenter(page) });
    await help.click();
    await page.getByRole('heading', { name: 'help', exact: true }).waitFor();
    assert.equal(await help.getAttribute('aria-current'), 'page');
    assert.equal(await tasks.getAttribute('aria-current'), null);
    await tasks.click();
    await page.getByRole('heading', { name: 'work', exact: true }).waitFor();
    assert.equal(await tasks.getAttribute('aria-current'), null, 'execution shortcut opens a filtered collection rather than selecting a primary page');
    await tasks.press('Tab');
    assert.equal(await help.evaluate(element => document.activeElement === element), true);
    assert.equal(await help.evaluate(element => getComputedStyle(element).outlineStyle), 'solid');
    await help.press('Enter');
    await page.getByRole('heading', { name: 'help', exact: true }).waitFor();
    const appMenu = page.getByRole('button', { name: '应用菜单', exact: true });
    assert.equal(await page.getByRole('button', { name: /^(查看|帮助|HiMind)$/ }).count(), 0, 'no parallel text menus');
    await appMenu.click();
    await page.getByRole('menuitem', { name: '关于 HiMind', exact: true }).waitFor();
    assert.equal(await page.getByRole('menuitem').count(), 4, 'offline menu retains directory/update/about/quit');
    const menuBox = await page.getByRole('menu').boundingBox();
    assert.ok(menuBox.x >= 0 && menuBox.x + menuBox.width <= width, 'application menu stays inside viewport');
    await page.screenshot({ path: resolve(evidence, `menu-${width}.png`), animations: 'disabled' });
    await appMenu.press('Escape');
    assert.equal(await page.getByRole('menu').count(), 0);
    assert.equal(await appMenu.evaluate(element => document.activeElement === element), true);
    await appMenu.press('Enter');
    await appMenu.press('Tab');
    assert.equal(await page.getByRole('menuitem', { name: '打开数据目录', exact: true }).evaluate(element => document.activeElement === element), true);
    await help.click();
    assert.equal(await page.getByRole('menu').count(), 0);
    const account = page.getByRole('button', { name: '打开账号菜单', exact: true });
    await account.click();
    await page.getByRole('menu', { name: '账号菜单' }).waitFor();
    await page.getByRole('menuitem', { name: '账号与凭据', exact: true }).click();
    assert.equal(await page.getByLabel('调用结果').textContent(), 'account-settings');
    await account.click();
    await page.getByRole('heading', { name: 'help', exact: true }).click();
    assert.equal(await page.getByRole('menu', { name: '账号菜单' }).count(), 0, 'account popup still closes outside');
    await page.emulateMedia({ reducedMotion: 'reduce' });
    assert.equal(await tasks.locator('.busy-indicator').evaluate(element => getComputedStyle(element).animationName), 'spin',
      'the shared busy indicator remains animated with reduced motion');
    await page.getByRole('button', { name: '结束任务', exact: true }).click();
    await page.waitForFunction(() => !document.querySelector('.app-status-chip.running'));
    assert.equal(await tasks.locator('.busy-indicator').count(), 0);
    await page.screenshot({ path: resolve(evidence, `idle-${width}.png`) });
    checks.push(`idle/running/multiple/dashboard/navigation/keyboard/reduced-motion/geometry ${width}`);
    await page.close();
  }
  const page = await browser.newPage({ viewport: { width: 360, height: 680 } });
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${url}?dashboard&back`, { timeout: 120000 });
  const appMenu = page.getByRole('button', { name: '应用菜单', exact: true });
  const openItem = async name => { await appMenu.click(); await page.getByRole('menuitem', { name, exact: true }).click(); };
  await openItem('打开工作台');
  assert.equal(await page.locator('output').textContent(), 'dashboard');
  await openItem('打开数据目录');
  assert.equal(await page.locator('output').textContent(), 'directory');
  await openItem('检查更新');
  assert.equal(await page.locator('output').textContent(), 'update');
  await appMenu.click();
  assert.equal(await page.getByRole('menuitem', { name: '正在检查更新', exact: true }).isDisabled(), true);
  await page.getByRole('menuitem', { name: '关于 HiMind', exact: true }).click();
  const about = page.getByRole('dialog', { name: 'HiMind Agent', exact: true });
  await about.waitFor();
  const mark = appMenu.locator('img');
  assert.equal(await mark.getAttribute('src'), '/brand/himind-app-18.svg');
  assert.equal(await mark.evaluate(async img => { await img.decode(); return img.width; }), 18);
  assert.equal(await about.locator('img').evaluate(async img => { await img.decode(); return img.width; }), 64);
  assert.deepEqual(await about.locator('p').allTextContents(), ['独立思考，共同成事。']);
  assert.ok(await about.getByRole('button', { name: '正在检查更新' }).isDisabled());
  assert.equal(await page.evaluate(() => document.activeElement?.textContent), '确定');
  await about.screenshot({ path: resolve(evidence, 'about.png') });
  await page.keyboard.press('Escape');
  assert.ok(await appMenu.evaluate(trigger => trigger === document.activeElement));
  assert.equal(await page.getByRole('dialog').count(), 0);
  await openItem('退出 HiMind Agent');
  assert.equal(await page.locator('output').textContent(), 'quit');
  await page.getByRole('button', { name: '返回来源', exact: true }).click();
  assert.equal(await page.locator('output').textContent(), 'back');
  const menuTriggerBox = await appMenu.boundingBox();
  const actionBox = await page.locator('.app-title-actions').boundingBox();
  assert.ok(menuTriggerBox.x + menuTriggerBox.width <= actionBox.x, 'brand and title actions do not overlap with source back');
  await page.evaluate(async () => (await import('/src/appearance/store.ts')).updateAppearance({ colorMode: 'dark' }));
  assert.equal(await page.locator('html').getAttribute('data-app-theme'), 'dark');
  await appMenu.click();
  await page.screenshot({ path: resolve(evidence, 'menu-dark-back-360.png'), animations: 'disabled' });
  await page.getByRole('menuitem', { name: '关于 HiMind', exact: true }).click();
  await about.screenshot({ path: resolve(evidence, 'about-dark.png') });
  assert.ok(await about.evaluate(node => node.scrollWidth === node.clientWidth));
  await page.keyboard.press('Escape');
  checks.push('dashboard/directory/update-busy/about/quit/source-back/dark-narrow');
  await page.close();
  for (const width of [1280, 360]) {
    const page = await browser.newPage({ viewport: { width, height: 820 } });
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/desktop-ui.html?product-preview&page=workflows&theme-overlays`, { timeout: 120000 });
    await page.getByRole('heading', { name: '备份检查', exact: true }).waitFor();
    geometry.push({ width, fixture: 'workflow', toggleAlignment: await checkToggleCenter(page) });
    if (width === 360) await page.evaluate(async () => (await import('/src/appearance/store.ts')).updateAppearance({ colorMode: 'dark' }));
    await page.getByRole('button', { name: '应用菜单', exact: true }).click();
    const menu = page.getByRole('menu');
    await menu.getByRole('menuitem', { name: '关于 HiMind', exact: true }).waitFor();
    await page.screenshot({ path: resolve(evidence, `workflow-menu-${width}.png`), animations: 'disabled' });
    const style = await menu.evaluate(node => { const style = getComputedStyle(node); return { opacity: Number(style.opacity), background: style.backgroundColor }; });
    assert.equal(style.opacity, 1, 'capture the settled menu, not the fade-in frame');
    assert.notEqual(style.background, 'rgba(0, 0, 0, 0)');
    checks.push(`application menu in workflow ${width}`);
    await page.close();
  }
  assert.deepEqual(errors, []);
  assert.deepEqual(hashes(), before, 'inputs stayed unchanged during validation');
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ result: 'PASS', checks, errors, geometry, inputs: before, elapsedMs: Date.now()-started }, null, 2));
  console.log(`PASS ${checks.length} titlebar scenario groups; no browser errors`);
} catch (error) {
  writeFileSync(resolve(evidence, 'failure.json'), JSON.stringify({ error: String(error), checks, errors, geometry }, null, 2));
  throw error;
} finally { await browser.close(); await server.close(); }
