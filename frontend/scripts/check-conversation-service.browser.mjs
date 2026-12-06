
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('conversation-service', { shortTemporary: true });
const server = await createServer({ root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false } });
await server.listen();
const browser = await chromium.launch({ channel: 'msedge' });
const checks = [];

try {
  const url = 'http://127.0.0.1:' + server.httpServer.address().port
    + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&conversation-service';
  for (const [width, colorScheme] of [1440, 1024, 768, 420, 360, 320].flatMap(width => ['light', 'dark'].map(theme => [width, theme]))) {
    const page = await browser.newPage({ viewport: { width, height: 820 }, colorScheme, reducedMotion: 'reduce' });
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    const choice = page.getByLabel('选择执行器和模型', { exact: true });
    const service = name => page.getByRole('group', { name, exact: true }).getByRole('button', { name: 'shared-model', exact: true });
    await page.goto(url, { waitUntil: 'domcontentloaded', timeout: 120000 });
    await choice.click();
    await service('backup').click();
    await page.waitForFunction(() => document.querySelector('[aria-label="选择执行器和模型"]')?.getAttribute('aria-description')?.endsWith('下一轮生效'));
    assert.match(await choice.getAttribute('title'), /backup/);
    assert.equal(await choice.evaluate(el => el === document.activeElement), true);
    await page.reload({ waitUntil: 'domcontentloaded' });
    await choice.click();
    assert.equal(await service('primary').getAttribute('aria-pressed'), 'false');
    assert.equal(await service('backup').getAttribute('aria-pressed'), 'true');
    const menu = page.getByRole('group', { name: '对话模型' });
    const bounds = await menu.boundingBox();
    assert.ok(bounds.x >= 0 && bounds.x + bounds.width <= width);
    await page.screenshot({ path: resolve(runtime.directory, `service-${width}-${colorScheme}.png`) });
    await page.keyboard.press('Escape');
    assert.equal(await choice.evaluate(el => el === document.activeElement), true);
    await choice.click();
    await page.getByRole('button', { name: '添加服务', exact: true }).click();
    assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-service-settings'))),
      { aiTab:'services', field:'conversation-add-service' });
    assert.deepEqual(errors, []);
    checks.push({ width, colorScheme, groupedModels:true, pending:true, retained:true, add:true, bounds });
    await page.close();
  }
  for (const [width, colorScheme] of [[1440, 'light'], [360, 'dark']]) {
    const page = await browser.newPage({ viewport: { width, height: 820 }, colorScheme, reducedMotion: 'reduce' });
    await page.goto(url.replace('workspace-preview&conversation-service', 'workbuddy-service'), { waitUntil: 'domcontentloaded' });
    await page.locator('summary[aria-label="对话执行器"]').click();
    await page.locator('button[data-executor="acp.workbuddy"]').click();
    const message = page.getByRole('textbox', { name: '消息' });
    const send = page.getByRole('button', { name: '发送', exact: true });
    await message.fill('WorkBuddy first message');
    assert.equal(await send.isDisabled(), true);
    await page.getByLabel('选择对话模型', { exact: true }).click();
    const model = id => page.getByRole('group', { name: id, exact: true }).getByRole('button', { name: 'shared-model', exact: true });
    assert.equal(await model('responses').isDisabled(), true);
    await model('backup').click();
    assert.equal(await send.isEnabled(), true);
    await page.screenshot({ path: resolve(runtime.directory, `workbuddy-${width}-${colorScheme}.png`) });
    await send.click();
    await page.waitForFunction(() => sessionStorage.getItem('fixture-workbuddy-first'));
    const first = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-workbuddy-first')));
    assert.equal(first.runtime_provider, 'acp.workbuddy');
    assert.deepEqual(first.service_route, { service_id:'backup', model_id:'shared-model', protocol:'openai-chat', revision:'test' });
    assert.equal(first.model_id, undefined);
    checks.push({width, colorScheme, workBuddyWithoutLogin:true});
    await page.close();
  }
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify(checks, null, 2));
  console.log(JSON.stringify({ checks: checks.length, evidence: runtime.directory }));
} finally {
  await browser.close();
  await server.close();
}

