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
const previewServer = createHttpServer((_request, response) => {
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
  await page.getByRole('button', { name: '启动开发会话' }).click();
  await page.getByText('静态文档 · 会话已绑定').waitFor();
  await page.frameLocator('iframe[title="本地网页预览"]').getByRole('heading', { name: 'Documentation Product Home' }).waitFor();
  const initialUrl = await page.locator('iframe').getAttribute('src');
  await page.getByRole('button', { name: '刷新网页' }).click();
  await page.waitForFunction(previous => document.querySelector('iframe')?.src !== previous, initialUrl);
  await page.getByRole('button', { name: '校验工程' }).click();
  await page.getByText(/himind\.conversation-preview\/v1/).waitFor();
  await page.getByRole('button', { name: '构建' }).click();
  await page.getByRole('button', { name: '打开构建产物' }).waitFor();
  await page.getByRole('button', { name: '打开构建产物' }).click();
  assert.equal(await page.evaluate(() => window.__previewBinding?.sessionId), 'docs-run-7');
  assert.equal(await page.evaluate(() => window.__openedArtifact), 'F:\\ProviderFixtures\\Documentation\\artifacts\\web');
  await page.evaluate(() => window.__restorePreviewBinding?.());
  await page.frameLocator('iframe[title="本地网页预览"]').getByRole('heading', { name: 'Documentation Product Home' }).waitFor();
  await page.waitForFunction(() => window.__previewBinding?.url === window.__documentationPreviewUrl
    && window.__previewBinding.browser.history[0] === window.__documentationPreviewUrl);
  const operations = await page.evaluate(() => window.__previewOperations);
  assert.deepEqual(operations, ['start', 'verify', 'build', 'status']);
  assert.equal(failures.length, 0);
  await page.screenshot({ path: resolve(evidence, 'documentation-provider.png'), fullPage: true });
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'second-product-web-provider-fixture', preview: 'Documentation Product', sessionId: 'docs-run-7', operations, failures }, null, 2));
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
