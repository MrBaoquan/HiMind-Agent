import assert from 'node:assert/strict';
import { createServer as createHttpServer } from 'node:http';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import react from '@vitejs/plugin-react';
import { createServer } from 'vite';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.PREVIEW_PROVIDER_EVIDENCE ?? resolve(root, '../target/conversation-preview-provider-browser');
mkdirSync(evidence, { recursive: true });
let previewRequests = 0;
const previewServer = createHttpServer((_request, response) => {
  previewRequests += 1;
  response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
  response.end('<!doctype html><html lang="en"><body><h1>Documentation Product Home</h1></body></html>');
});
await new Promise((resolvePromise, reject) => previewServer.once('error', reject).listen(0, '127.0.0.1', resolvePromise));
const previewUrl = `http://127.0.0.1:${previewServer.address().port}/`;
const vitePort = await availablePort();
const server = await createServer({
  root,
  configFile: false,
  cacheDir: resolve(evidence, 'vite-cache'),
  plugins: [react(), {
    name: 'conversation-preview-provider-fixture',
    configureServer(vite) {
      vite.middlewares.use('/__documentation-preview', async (_request, response) => {
        response.setHeader('Content-Type', 'text/html');
        response.end(await vite.transformIndexHtml('/__documentation-preview', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/conversation-preview-provider.fixture.tsx"></script></body></html>'));
      });
    },
  }],
  server: { host: '127.0.0.1', port: vitePort, strictPort: true, hmr: false },
});
const browserUrl = `http://127.0.0.1:${(await server.listen().then(() => server.httpServer.address().port))}/__documentation-preview`;
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const page = await browser.newPage({ viewport: { width: 700, height: 900 } });
const failures = [];

try {
  page.on('pageerror', error => failures.push(error.message));
  await page.goto(browserUrl);
  await page.evaluate(url => { window.__documentationPreviewUrl = url; }, previewUrl);
  await page.getByRole('button', { name: '启动开发会话' }).waitFor();
  await page.getByRole('button', { name: '启动开发会话' }).click();
  await page.getByText('运行中', { exact: true }).waitFor();
  assert.equal(await page.getByText('万象匣', { exact: true }).count(), 0);
  const previewFrame = page.frameLocator('iframe[title="本地网页预览"]');
  await previewFrame.getByRole('heading', { name: 'Documentation Product Home' }).waitFor();

  const iframe = page.locator('iframe[title="本地网页预览"]');
  const initialBox = await iframe.boundingBox();
  const initialUrl = await iframe.getAttribute('src');
  const more = page.getByRole('button', { name: '更多', exact: true });
  await more.focus();
  await more.press('ArrowDown');
  const menu = page.getByRole('menu', { name: '更多' });
  await menu.getByRole('menuitem', { name: '刷新预览' }).waitFor();
  const beforeRefresh = previewRequests;
  await menu.getByRole('menuitem', { name: '刷新预览' }).press('Enter');
  await page.waitForFunction(previous => document.querySelector('iframe')?.src !== previous, initialUrl);
  assert.ok(previewRequests > beforeRefresh, 'the preview toolbar refresh reaches the real local server');
  await page.getByRole('button', { name: '更多', exact: true }).click();
  const commandMenu = page.getByRole('menu', { name: '更多' });
  await commandMenu.getByRole('group', { name: '开发' }).getByRole('menuitem', { name: '会话详情' }).waitFor();
  await commandMenu.getByRole('menuitem', { name: '构建与校验' }).click();
  assert.equal(await page.locator('.conversation-managed-preview-build-toggle').getAttribute('aria-expanded'), 'true');
  const buildFrame = await iframe.boundingBox();
  const buildDock = await page.locator('.conversation-managed-preview-build-dock').boundingBox();
  const buildPanel = await page.locator('.conversation-managed-preview-build-panel').boundingBox();
  await page.screenshot({ path: resolve(evidence, 'build-expanded.png'), fullPage: true });
  console.log('Build expansion geometry', JSON.stringify({ initialBox, buildFrame, buildDock, buildPanel }));
  assert.ok(initialBox && buildFrame && buildFrame.height > 300 && buildDock && buildPanel
    && buildFrame.y + buildFrame.height <= buildDock.y + 1
    && buildDock.y + buildDock.height <= 900,
    JSON.stringify({ initialBox, buildFrame, buildDock, buildPanel }));
  await page.getByRole('button', { name: '校验工程' }).click();
  await page.getByRole('region', { name: '最近操作结果' }).getByText('工程校验通过', { exact: true }).waitFor();
  await page.evaluate(() => { window.__failPreviewVerify = true; });
  await page.getByRole('button', { name: '校验工程' }).click();
  await page.getByRole('alert').getByText('Document title is missing.').waitFor();
  const raw = page.locator('details pre');
  assert.equal(await raw.isVisible(), false);
  await page.getByText('查看工具回执').click();
  await raw.getByText(/himind\.conversation-preview\/v1/).waitFor();
  await page.locator('.conversation-managed-preview-build-toggle').click();
  assert.equal(await raw.isVisible(), false);
  await page.getByRole('button', { name: '更多', exact: true }).click();
  await page.getByRole('menu', { name: '更多' }).getByRole('menuitem', { name: '构建与校验' }).click();
  await page.getByRole('button', { name: '构建工程' }).click();
  await page.getByText(/退出码 0 · 12 个文件/).waitFor();
  await page.getByRole('button', { name: '打开产物' }).click();

  await page.locator('.conversation-managed-preview-project').click();
  const details = page.getByRole('region', { name: '工程与会话' });
  await details.getByText('docs-run-7').waitFor();
  const detailsFrame = await iframe.boundingBox();
  const detailsBox = await details.boundingBox();
  assert.ok(detailsFrame && detailsBox && detailsFrame.height > 300
    && detailsFrame.y + detailsFrame.height <= detailsBox.y + 1,
    JSON.stringify({ detailsFrame, detailsBox }));
  await previewFrame.getByRole('heading', { name: 'Documentation Product Home' }).waitFor();
  await page.keyboard.press('Escape');
  await details.waitFor({ state: 'detached' });
  assert.equal(await page.locator('.conversation-managed-preview-project').evaluate(element => element === document.activeElement), true);
  await page.locator('.conversation-managed-preview-project').click();
  await details.getByRole('button', { name: '更换工程' }).click();
  await page.getByRole('button', { name: '返回当前工程' }).click();
  await page.evaluate(() => window.__restorePreviewBinding?.());
  await page.waitForFunction(() => window.__previewOperations.at(-1) === 'status');
  await page.frameLocator('iframe[title="本地网页预览"]').getByRole('heading', { name: 'Documentation Product Home' }).waitFor();

  const geometry = await page.evaluate(() => window.__previewPickerGeometry);
  assert.deepEqual(geometry.captureRegion, { x: .2, y: .1, width: .6000000000000001, height: .6 });
  assert.deepEqual(geometry.elementRegion, { x: .2, y: .25, width: .3, height: .18 });
  assert.equal(geometry.invalidElement, undefined);

  await page.evaluate(() => window.__openPreviewPicker('element'));
  let pickSurface = page.getByRole('group', { name: '点选元素画面' });
  await pickSurface.waitFor();
  const pickerViewport = page.getByRole('group', { name: '预览选取区域' });
  const pickerViewportBox = await pickerViewport.boundingBox();
  const pickerBox = await pickSurface.boundingBox();
  assert.ok(pickerViewportBox && pickerBox
    && pickerBox.x >= pickerViewportBox.x
    && pickerBox.y >= pickerViewportBox.y
    && pickerBox.x + pickerBox.width <= pickerViewportBox.x + pickerViewportBox.width
    && pickerBox.y + pickerBox.height <= pickerViewportBox.y + pickerViewportBox.height,
    JSON.stringify({ pickerViewportBox, pickerBox }));
  assert.equal(await page.getByRole('dialog', { name: '网页批注' }).count(), 0);
  await page.keyboard.press('Escape');
  await pickSurface.waitFor({ state: 'detached' });
  assert.equal(await page.evaluate(() => window.__pickerConfirmation), undefined);

  await page.evaluate(() => window.__openPreviewPicker('region'));
  pickSurface = page.getByRole('group', { name: '框选区域画面' });
  const pickBox = await pickSurface.boundingBox();
  assert.ok(pickBox);
  await page.mouse.move(pickBox.x + pickBox.width * .15, pickBox.y + pickBox.height * .2);
  await page.mouse.down();
  await page.mouse.move(pickBox.x + pickBox.width * .7, pickBox.y + pickBox.height * .75, { steps: 5 });
  await page.mouse.up();
  const regionConfirm = page.locator('.preview-picker-fixture').getByRole('region', { name: '网页批注' });
  await regionConfirm.getByRole('button', { name: '重新框选' }).waitFor();
  assert.equal(await page.getByRole('dialog', { name: '网页批注' }).count(), 0);
  const crop = regionConfirm.getByRole('img', { name: '所选区域截图' });
  await crop.waitFor();
  await regionConfirm.getByRole('button', { name: '重新框选' }).click();
  pickSurface = page.getByRole('group', { name: '框选区域画面' });
  await pickSurface.waitFor();
  await page.keyboard.press('Escape');
  await pickSurface.waitFor({ state: 'detached' });
  await page.evaluate(() => window.__openPreviewPicker('region'));
  pickSurface = page.getByRole('group', { name: '框选区域画面' });
  const secondBox = await pickSurface.boundingBox();
  assert.ok(secondBox);
  await page.mouse.move(secondBox.x + secondBox.width * .15, secondBox.y + secondBox.height * .2);
  await page.mouse.down();
  await page.mouse.move(secondBox.x + secondBox.width * .7, secondBox.y + secondBox.height * .75, { steps: 5 });
  await page.mouse.up();
  await page.locator('.conversation-browser-capture-image img').evaluate(image => image.decode());
  await regionConfirm.getByRole('button', { name: '加入对话草稿' }).click();
  await page.waitForFunction(() => Boolean(window.__pickerConfirmation));
  const regionResult = await page.evaluate(() => window.__pickerConfirmation);
  assert.equal(regionResult.mode, 'region');
  assert.ok(regionResult.comment.region.width > .5);
  assert.equal(await page.evaluate(() => window.__previewAttachment?.type), 'image/png');

  await page.evaluate(() => window.__openPreviewPicker('element'));
  pickSurface = page.getByRole('group', { name: '点选元素画面' });
  const elementBox = await pickSurface.boundingBox();
  assert.ok(elementBox);
  const targetPoint = { x: elementBox.x + elementBox.width * .35, y: elementBox.y + elementBox.height * .34 };
  await page.mouse.move(targetPoint.x, targetPoint.y);
  await page.getByText('<button> 主要操作').waitFor();
  await page.mouse.click(targetPoint.x, targetPoint.y);
  const elementConfirm = page.locator('.preview-picker-fixture').getByRole('region', { name: '网页批注' });
  await elementConfirm.getByText('<button> 主要操作').waitFor();
  await elementConfirm.getByRole('button', { name: '重新点选' }).click();
  pickSurface = page.getByRole('group', { name: '点选元素画面' });
  await pickSurface.waitFor();
  const lockBox = await pickSurface.boundingBox();
  assert.ok(lockBox);
  await page.mouse.move(lockBox.x + lockBox.width * .35, lockBox.y + lockBox.height * .34);
  await page.getByText('<button> 主要操作').waitFor();
  await page.mouse.click(lockBox.x + lockBox.width * .35, lockBox.y + lockBox.height * .34);
  await page.locator('.conversation-browser-capture-image img').evaluate(image => image.decode());
  await elementConfirm.getByRole('button', { name: '加入对话草稿' }).click();
  await page.waitForFunction(() => Boolean(window.__pickerConfirmation));
  assert.equal((await page.evaluate(() => window.__pickerConfirmation)).comment.element.label, '主要操作');

  await page.evaluate(() => window.__openPreviewPicker('viewport'));
  const viewportConfirm = page.locator('.preview-picker-fixture').getByRole('region', { name: '网页批注' });
  await page.locator('.conversation-browser-capture-image img').evaluate(image => image.decode());
  await viewportConfirm.getByRole('button', { name: '加入对话草稿' }).click();
  await page.waitForFunction(() => Boolean(window.__pickerConfirmation));
  assert.equal((await page.evaluate(() => window.__pickerConfirmation)).mode, 'viewport');

  await page.setViewportSize({ width: 320, height: 640 });
  const layout = await iframe.boundingBox();
  assert.ok(layout?.height > 300 && layout.width <= 320, JSON.stringify(layout));

  await page.evaluate(() => window.__openToolbarContract?.());
  const toolbarContract = page.locator('.managed-preview-toolbar-contract');
  const toolbar = toolbarContract.locator('.conversation-managed-preview-toolbar');
  await toolbar.waitFor();
  const projectLabel = toolbar.locator('.conversation-managed-preview-project > span');
  const projectMetrics = await projectLabel.evaluate(element => ({ clientWidth: element.clientWidth, scrollWidth: element.scrollWidth }));
  assert.ok(projectMetrics.scrollWidth > projectMetrics.clientWidth, JSON.stringify(projectMetrics));
  const pick = toolbar.getByRole('button', { name: '选取 · 框选区域' });
  const pickMenuButton = toolbar.getByRole('button', { name: '选取方式' });
  const moreButton = toolbar.getByRole('button', { name: '更多' });
  await pick.waitFor();
  await pickMenuButton.waitFor();
  await moreButton.waitFor();
  const toolbarPickBox = await pick.boundingBox();
  const pickMenuBox = await pickMenuButton.boundingBox();
  assert.ok((await pick.boundingBox())?.width >= 48, 'the labeled pick action remains visible at 320px');
  assert.ok(pickMenuBox?.width >= 40, 'the split-menu affordance has a 40px hit target at 320px');
  assert.ok(toolbarPickBox && pickMenuBox && pickMenuBox.x - (toolbarPickBox.x + toolbarPickBox.width) >= 4,
    JSON.stringify({ toolbarPickBox, pickMenuBox }));

  await pickMenuButton.focus();
  await pickMenuButton.press('ArrowDown');
  const pickMenu = page.getByRole('menu', { name: '选取方式' });
  await pickMenu.getByRole('menuitem', { name: '框选区域' }).waitFor();
  await pickMenu.getByRole('menuitem', { name: '点选元素' }).click();
  assert.deepEqual(await page.evaluate(() => window.__pickedModes), ['element']);
  await toolbar.getByRole('button', { name: '选取 · 点选元素' }).click();
  assert.deepEqual(await page.evaluate(() => window.__pickedModes), ['element', 'element']);
  await pickMenuButton.click();
  await page.getByRole('menu', { name: '选取方式' }).getByRole('menuitem', { name: '截取可视区' }).click();
  await toolbar.getByRole('button', { name: '选取 · 截取可视区' }).click();
  await pickMenuButton.click();
  await page.getByRole('menu', { name: '选取方式' }).getByRole('menuitem', { name: '框选区域' }).click();
  await toolbar.getByRole('button', { name: '选取 · 框选区域' }).click();
  assert.deepEqual(await page.evaluate(() => window.__pickedModes), ['element', 'element', 'viewport', 'viewport', 'region', 'region']);

  await moreButton.focus();
  await moreButton.press('ArrowUp');
  const toolbarMenu = page.getByRole('menu', { name: '更多' });
  await toolbarMenu.getByRole('group', { name: '预览' }).getByRole('menuitem', { name: '回传浏览器错误' }).waitFor();
  await toolbarMenu.getByRole('group', { name: '视口' }).getByRole('menuitem', { name: '切换到手机视口' }).waitFor();
  await toolbarMenu.getByRole('menuitem', { name: '放大' }).waitFor();
  await toolbarMenu.getByRole('menuitem', { name: '在网页中查找' }).waitFor();
  await toolbarMenu.getByRole('menuitem', { name: '构建与校验' }).waitFor();
  await toolbarMenu.getByRole('menuitem', { name: '会话详情' }).waitFor();
  assert.equal(await toolbarMenu.getByRole('menuitem', { name: '点选元素' }).count(), 0,
    'selection modes remain in the dedicated picker menu');
  await page.keyboard.press('Escape');
  assert.equal(await moreButton.evaluate(element => element === document.activeElement), true);

  await page.evaluate(() => window.__closeToolbarContract?.());
  const operations = await page.evaluate(() => window.__previewOperations);
  assert.deepEqual(operations, ['start', 'verify', 'verify', 'build', 'status']);
  assert.equal(failures.length, 0);
  await page.screenshot({ path: resolve(evidence, 'documentation-provider.png'), fullPage: true });
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'second-product-web-provider-fixture', preview: 'Documentation Product', sessionId: 'docs-run-7', operations, failures, compactPreview: layout }, null, 2));
  console.log('Conversation preview provider accepted an unrelated documentation web product');
} finally {
  await browser.close();
  await server.close();
  previewServer.close();
}

async function availablePort() {
  const probe = createHttpServer();
  await new Promise((resolvePromise, reject) => probe.once('error', reject).listen(0, '127.0.0.1', resolvePromise));
  const address = probe.address();
  if (!address || typeof address === 'string') throw new Error('Could not reserve a local test port');
  await new Promise((resolvePromise, reject) => probe.close(error => error ? reject(error) : resolvePromise()));
  return address.port;
}
