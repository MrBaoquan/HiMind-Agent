// Browser contracts only. Recorded native requests do not prove OS window behavior.
import assert from 'node:assert/strict';
import {mkdir, readFile, writeFile} from 'node:fs/promises';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium} from 'playwright';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const output = path.resolve(process.env.HIMIND_PLUGIN_SHELL_EVIDENCE || path.join(root, '../.himind/reviews/plugin-startup-20261124/implementation-browser'));
const pluginRoot = path.resolve(process.env.HIMIND_PLUGIN_SHELL_ROOT || path.join(root, '../himind-extensions/plugins'));
await mkdir(output, {recursive: true});
const shell = await readFile(path.join(root, 'integrations/plugin-view/shell.js'), 'utf8');
const stylesheet = await readFile(path.join(root, 'integrations/plugin-view/shell.css'), 'utf8');
const metadata = {
  title: '开源热榜',
  description: '按日期归档，期内按采集组阅读。',
  icon: 'data:image/png;base64,' + (await readFile(path.join(pluginRoot, 'tech-radar/assets/icon.png'))).toString('base64'),
  brand: 'data:image/png;base64,' + (await readFile(path.join(root, 'icons/himind-signature.png'))).toString('base64'),
};
const initializationScript = `(() => {
  const state = {maximized: false, focused: true};
  window.__actions = [];
  window.__TAURI_INTERNALS__ = {invoke: async (_, {action}) => {
    window.__actions.push(action);
    if (window.__rejectAction) throw Error('桥接失败');
    if (action === 'toggle_maximize') state.maximized = !state.maximized;
    return {...state};
  }};
  const metadata = ${JSON.stringify(metadata)};
  const stylesheet = ${JSON.stringify(stylesheet)};
  ${shell}
})();`;
const browser = await chromium.launch({headless: true, channel: process.env.HIMIND_BROWSER_CHANNEL || undefined});
const context = await browser.newContext({viewport: {width: 1100, height: 760}});
await context.addInitScript(initializationScript);
const errors = [];
const results = [];
context.on('page', page => page.on('pageerror', error => errors.push(error.message)));
await context.route('http://shell.test/**', route => route.fulfill({
  contentType: 'text/html; charset=utf-8',
  body: `<!doctype html><html><head><meta charset="utf-8">
    <script>${route.request().url().includes('legacy') ? '' : "HiMindView.begin('正在准备内容…')"}</script>
    <style>body{background:#f5f6f4;padding:0}main{min-height:1800px}#panel{position:fixed;inset:16px;display:none;background:white}</style>
    </head><body><main><h1>Plugin content</h1><button id="content">内容操作</button></main>
    <div id="panel">Fixed panel</div><dialog id="modal"><button>关闭对话框</button></dialog></body></html>`,
}));
// Use real markup/styles with business scripts disabled. This fixture implements
// the documented viewport contract; Rust tests cover the actual CSS rewriting.
await context.route('http://plugin-assets.test/**', async route => {
  const url = new URL(route.request().url());
  const file = path.resolve(pluginRoot, '.' + decodeURIComponent(url.pathname));
  if (!file.startsWith(pluginRoot + path.sep)) return route.abort();
  let body = await readFile(file);
  const extension = path.extname(file);
  if (extension === '.html') {
    body = body.toString('utf8').replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, '')
      .replace('<head>', '<head><meta charset="utf-8"><script>HiMindView.begin("正在准备界面…")</script>');
  }
  if (extension === '.css') {
    body = body.toString('utf8').replace(/\b100d?vh\b/g, value => `var(--himind-viewport-height, ${value})`);
  }
  return route.fulfill({body, contentType: extension === '.html' ? 'text/html; charset=utf-8'
    : extension === '.css' ? 'text/css; charset=utf-8' : extension === '.svg' ? 'image/svg+xml' : 'image/png'});
});

async function fresh(viewport) {
  const page = await context.newPage();
  if (viewport) await page.setViewportSize(viewport);
  await page.goto('http://shell.test/explicit');
  await page.waitForFunction(() => Boolean(document.querySelector('himind-plugin-shell')?.shadowRoot));
  return page;
}
async function ready(page) {
  await page.evaluate(() => HiMindView.ready());
  await page.waitForFunction(() => document.querySelector('himind-plugin-shell').shadowRoot.querySelector('.startup').hidden);
}
async function geometry(page) {
  return page.evaluate(() => {
    const host = document.querySelector('himind-plugin-shell');
    const shadow = host.shadowRoot;
    const rect = element => {
      const r = element.getBoundingClientRect();
      return {x: r.x, y: r.y, width: r.width, height: r.height, right: r.right, bottom: r.bottom};
    };
    return {
      viewport: {width: innerWidth, height: innerHeight}, theme: host.dataset.theme,
      titlebar: rect(shadow.querySelector('.titlebar')), composition: rect(shadow.querySelector('.composition')),
      signature: rect(shadow.querySelector('.signature span')), actions: rect(shadow.querySelector('.actions')),
      body: rect(document.body), controls: [...shadow.querySelectorAll('.controls button')].map(rect),
      overflow: document.documentElement.scrollWidth > innerWidth,
      animations: shadow.querySelector('.traveller').getAnimations().length,
    };
  });
}

try {
  const page = await fresh();
  const chrome = page.locator('himind-plugin-shell');
  assert.equal(await page.evaluate(() => HiMindView.state), 'loading');
  assert.equal(await page.locator('body').getAttribute('aria-busy'), 'true');
  assert.equal(await page.locator('#content').evaluate(e => Boolean(e.closest('[inert]'))), true);
  await chrome.locator('[data-window=minimize]').click();
  await chrome.locator('[data-window=maximize]').click();
  await chrome.getByRole('button', {name: '还原窗口', exact: true}).waitFor();
  await chrome.locator('[data-window=maximize]').click();
  await chrome.locator('.drag-space').dblclick();
  await chrome.getByRole('button', {name: '还原窗口', exact: true}).waitFor();
  await chrome.locator('.drag-space').click();
  await chrome.locator('.controls [data-window=close]').click();
  assert.deepEqual(await page.evaluate(() => __actions), [
    'state', 'minimize', 'toggle_maximize', 'toggle_maximize', 'drag', 'toggle_maximize', 'drag', 'close',
  ]);
  await chrome.locator('[data-window=minimize]').focus();
  await page.keyboard.press('Tab');
  await page.keyboard.press('Enter');
  assert.equal(await chrome.evaluate(e => e.shadowRoot.activeElement?.dataset.window), 'maximize');
  await ready(page);
  assert.equal(await page.locator('body').getAttribute('aria-busy'), null);
  assert.equal((await geometry(page)).body.y, 48);
  await page.locator('#content').click();
  await page.evaluate(() => {
    document.querySelector('himind-plugin-viewport').scrollTop = 700;
    document.querySelector('#panel').style.display = 'block';
  });
  const before = await page.locator('#panel').boundingBox();
  await page.evaluate(() => { document.querySelector('himind-plugin-viewport').scrollTop = 900; });
  assert.deepEqual(await page.locator('#panel').boundingBox(), before);
  assert.equal(before.y, 64);
  await page.evaluate(() => { document.querySelector('#panel').style.display = 'none'; document.body.style.overflow = 'hidden'; });
  await page.waitForFunction(() => getComputedStyle(document.querySelector('himind-plugin-viewport')).overflowY === 'hidden');
  await page.evaluate(() => document.body.style.removeProperty('overflow'));
  await page.waitForFunction(() => getComputedStyle(document.querySelector('himind-plugin-viewport')).overflowY === 'auto');
  await page.evaluate(() => document.querySelector('#modal').showModal());
  await chrome.locator('[data-window=minimize]').click();
  await page.evaluate(() => { const nested = document.createElement('dialog'); nested.id = 'nested'; document.body.append(nested); nested.showModal(); });
  await chrome.locator('[data-window=maximize]').click();
  await page.evaluate(() => document.querySelector('#nested').remove());
  await chrome.locator('[data-window=minimize]').click();
  await page.evaluate(() => document.querySelector('#modal').close());
  await chrome.locator('[data-window=maximize]').click();
  await page.evaluate(() => { window.__rejectAction = true; });
  await chrome.locator('[data-window=minimize]').click();
  await chrome.getByRole('alert').filter({hasText: '窗口操作未完成'}).waitFor();
  results.push({scenario: 'document-start, window requests, keyboard, ready, fixed panels, nested modal, bridge failure', passed: true});
  await page.close();

  const slow = await fresh();
  await slow.waitForFunction(() => HiMindView.state === 'slow', null, {timeout: 20000});
  await slow.getByRole('button', {name: '继续等待', exact: true}).click();
  assert.equal(await slow.evaluate(() => HiMindView.state), 'loading');
  await slow.waitForFunction(() => HiMindView.state === 'slow', null, {timeout: 20000});
  await slow.evaluate(() => { HiMindView.ready(); HiMindView.fail('首屏提交失败'); });
  await slow.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  assert.equal(await slow.evaluate(() => HiMindView.state), 'failed');
  await slow.getByRole('button', {name: '重试', exact: true}).click();
  await slow.waitForFunction(() => HiMindView.state === 'loading');
  results.push({scenario: 'slow, wait reset, ready/fail race, retry navigation', passed: true});
  await slow.close();
  const legacy = await context.newPage();
  await legacy.goto('http://shell.test/legacy');
  await legacy.waitForFunction(() => HiMindView.state === 'ready');
  results.push({scenario: 'legacy load fallback', passed: true});
  await legacy.close();

  for (const width of [360, 480, 768, 1024, 1440]) {
    for (const theme of ['light', 'dark']) {
      const page = await fresh({width, height: width <= 480 ? 360 : 760});
      await page.evaluate(t => { document.documentElement.dataset.theme = t; }, theme);
      await page.waitForFunction(t => document.querySelector('himind-plugin-shell').dataset.theme === t, theme);
      const loading = await geometry(page);
      await page.evaluate(() => HiMindView.fail('无法读取当前工作区。'.repeat(40)));
      const failed = await geometry(page);
      assert.equal(failed.overflow, false);
      assert.equal(failed.titlebar.width, width);
      assert.equal(failed.composition.y, loading.composition.y);
      assert.ok(failed.signature.y >= failed.actions.bottom + 24);
      assert.ok(failed.controls.every(r => r.width >= 40 && r.height >= 40 && r.right <= width));
      await page.locator('himind-plugin-shell .startup').evaluate(e => { e.scrollTop = e.scrollHeight; });
      assert.equal(await page.getByRole('button', {name: '重试', exact: true}).isVisible(), true);
      if (width === 1024 || width === 360) await page.screenshot({path: path.join(output, `shell-${theme}-${width}-failure.png`)});
      results.push({scenario: 'layout matrix', width, theme, loading, failed, passed: true});
      await page.close();
    }
  }
  for (const plugin of ['tech-radar', 'work-log', 'media-library', 'media-downloader', 'media-toolkit', 'media-studio']) {
    const page = await context.newPage();
    await page.goto(`http://plugin-assets.test/${plugin}/ui/${plugin === 'media-downloader' ? 'download' : 'index'}.html`);
    await ready(page);
    const measured = await geometry(page);
    assert.equal(measured.body.y, 48);
    assert.equal(measured.body.bottom, 760);
    assert.equal(measured.titlebar.bottom, 48);
    const pluginGeometry = await page.evaluate(() => {
      const rect = document.querySelector('.app-shell,.topbar,main')?.getBoundingClientRect();
      return {root: rect ? {top: rect.top, bottom: rect.bottom, height: rect.height} : null,
        viewportHeight: document.querySelector('himind-plugin-viewport').clientHeight};
    });
    assert.ok(!pluginGeometry.root || pluginGeometry.root.top >= 48);
    if (plugin === 'media-library') {
      await page.evaluate(() => document.querySelector('#visual-service-dialog').showModal());
      await page.locator('himind-plugin-shell [data-window=minimize]').click();
      await page.evaluate(() => document.querySelector('#visual-service-dialog').close());
    }
    if (plugin === 'media-downloader') {
      await page.evaluate(() => {
        const label = document.createElement('label');
        label.style.cssText = 'position:absolute;left:200px;top:100px';
        label.innerHTML = '<span>选择质量</span><select id="fixture-select"><option>默认</option><option>高清</option></select>';
        document.body.append(label);
      });
      await page.addScriptTag({content: await readFile(path.join(pluginRoot, 'media-downloader/ui/desktop.js'), 'utf8')});
      await page.evaluate(() => MediaDesktop.init());
      const button = page.locator('#fixture-select-control');
      await button.click();
      const anchor = await button.boundingBox();
      const popup = await page.locator('#desktop-select-popup').boundingBox();
      assert.equal(popup.y, anchor.y + anchor.height + 4);
      assert.equal(popup.x, anchor.x);
    }
    await page.screenshot({path: path.join(output, `plugin-${plugin}-static.png`)});
    results.push({scenario: 'actual plugin static markup/CSS compatibility; business scripts disabled', plugin,
      geometry: measured, pluginGeometry, passed: true});
    await page.close();
  }
  const reduced = await fresh();
  await reduced.evaluate(() => {
    for (const element of document.querySelector('himind-plugin-shell').shadowRoot.querySelectorAll('.traveller,.echo,.breath')) {
      for (const animation of element.getAnimations()) { animation.pause(); animation.currentTime = 1900; }
    }
  });
  await reduced.screenshot({path: path.join(output, 'shell-light-loading-flow.png')});
  await reduced.evaluate(() => { document.documentElement.dataset.theme = 'dark'; });
  await reduced.screenshot({path: path.join(output, 'shell-dark-loading-flow.png')});
  await reduced.close();
  // A CSSAnimation paused through JS stays observable after animation:none in
  // Edge. Test reduced motion in a fresh document without screenshot freezing.
  const still = await fresh();
  await still.emulateMedia({reducedMotion: 'reduce'});
  await still.waitForFunction(() => {
    const node=document.querySelector('himind-plugin-shell').shadowRoot.querySelector('.traveller');
    return getComputedStyle(node).animationName === 'none' && node.getAnimations().length === 0;
  });
  assert.equal((await geometry(still)).animations, 0);
  await still.evaluate(() => { document.documentElement.dataset.theme = 'dark'; });
  await still.screenshot({path: path.join(output, 'shell-dark-loading.png')});
  await still.evaluate(() => { document.documentElement.dataset.theme = 'light'; });
  await still.screenshot({path: path.join(output, 'shell-light-loading.png')});
  await ready(still);
  await still.close();
  assert.deepEqual(errors, []);
  await writeFile(path.join(output, 'browser-contracts.json'), JSON.stringify({
    kind: 'mock-native-bridge browser contracts, not production native E2E', results, errors,
  }, null, 2));
  console.log(`PASS ${results.length} browser contract scenarios; native E2E still required. Evidence: ${output}`);
} catch (error) {
  await writeFile(path.join(output, 'failure.json'), JSON.stringify({error:String(error),results,errors},null,2));
  throw error;
} finally {
  await context.close();
  await browser.close();
}
