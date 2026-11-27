import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(fileURLToPath(new URL('..', import.meta.url)));
const runtime = createRuntime('browser', { shortTemporary: true });
const require = createRequire(import.meta.url);
const { chromium } = process.env.PLAYWRIGHT_MODULE
  ? await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href)
  : require('playwright');
const cssPath = resolve(root, 'styles.css');
const css = readFileSync(cssPath, 'utf8');
const sourceSha256 = createHash('sha256').update(css).digest('hex');
mkdirSync(runtime.directory, { recursive: true });
const server = await createServer({
  root,
  cacheDir: runtime.cache,
  configFile: false,
  plugins: [react()],
  server: { host: '127.0.0.1', port: 0 },
});
await server.listen();

let browser;
try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
} catch (error) {
  writeFileSync(resolve(runtime.directory, 'chromium-default-failure.txt'), String(error));
  if (process.env.CHROMIUM_EXECUTABLE) throw error;
  browser = await chromium.launch({ headless: true, channel: 'msedge' });
}

const results = [];
try {
  const page = await browser.newPage({ viewport: { width: 420, height: 160 } });
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const address = server.httpServer.address();
  await page.goto(`http://127.0.0.1:${address.port}/scripts/fixtures/busy-indicator.html`);
  const indicator = page.locator('.busy-indicator');
  await indicator.waitFor();

  for (const reducedMotion of ['no-preference', 'reduce']) {
    await page.emulateMedia({ reducedMotion });
    const before = await indicator.evaluate(element => {
      const style = getComputedStyle(element);
      return {
        animationName: style.animationName,
        duration: style.animationDuration,
        iterations: style.animationIterationCount,
        playState: style.animationPlayState,
        transform: style.transform,
      };
    });
    assert.equal(before.animationName, 'spin', `${reducedMotion}: the progress icon must use the spinner animation`);
    assert.equal(before.duration, '0.8s', `${reducedMotion}: the spinner must keep a perceptible 0.8-second cycle`);
    assert.equal(before.iterations, 'infinite', `${reducedMotion}: the spinner must continue during an indeterminate task`);
    assert.equal(before.playState, 'running', `${reducedMotion}: the spinner animation must be active`);
    assert.equal(await page.getByRole('status').innerText(), '正在检查项目并生成版本');
    await page.waitForFunction(previous => {
      const element = document.querySelector('.busy-indicator');
      return element && getComputedStyle(element).transform !== previous;
    }, before.transform, { timeout: 1500 });
    const after = await indicator.evaluate(element => getComputedStyle(element).transform);
    assert.notEqual(after, before.transform, `${reducedMotion}: the indicator transform must change over time`);
    results.push({ reduced_motion: reducedMotion, before_transform: before.transform, after_transform: after });
    if (reducedMotion === 'reduce') {
      await page.screenshot({ path: resolve(runtime.directory, 'busy-indicator-reduced-motion.png') });
    }
  }
  assert.deepEqual(errors, [], 'the actual BusyIndicator component must render without browser errors');

  const result = {
    status: 'passed',
    scope: 'current product CSS, real Chromium computed-style and transform sampling',
    source: cssPath,
    source_sha256: sourceSha256,
    results,
  };
  const resultPath = resolve(runtime.directory, 'result.json');
  writeFileSync(resultPath, `${JSON.stringify(result, null, 2)}\n`, 'utf8');
  console.log(JSON.stringify({ ...result, screenshot: resolve(runtime.directory, 'busy-indicator-reduced-motion.png'), receipt: resultPath }, null, 2));
} finally {
  await browser.close();
  await server.close();
}
