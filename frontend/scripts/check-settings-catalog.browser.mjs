import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { dirname, resolve } from 'node:path';
import { writeFileSync } from 'node:fs';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('settings-catalog', { shortTemporary: true });
const require = createRequire(import.meta.url);
const { chromium } = process.env.PLAYWRIGHT_MODULE ? await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href) : require('playwright');
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, channel: 'msedge' });
const page = await browser.newPage({ viewport: { width: 980, height: 720 } });
const errors = [], checks = [];
const craftOnly = process.argv.includes('--craft-only');
page.on('pageerror', error => errors.push(error.message));
const find = page.getByRole('searchbox', { name: '搜索设置', exact: true });
try {
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/desktop-ui.html?product-preview&page=settings`, { timeout: 120000 });
  assert.equal(await page.locator('.settings-rail-group').count(), 5);
  assert.equal(await page.locator('.settings-rail-nav button').count(), 14);
  if (!craftOnly) {
  for (const [query, id] of [
    ['开机自启', 'auto-start'], ['完全放行', 'approval-profile'], ['Unreal', 'unreal-editor'],
    ['存储占用', 'data-storage'], ['数据目录', 'data-storage'], ['等待确认时间', 'approval-timeout'],
    ['审批提醒', 'notification-mode'], ['备份', 'backup-export'], ['微信', 'personal-im'],
    ['远程控制', 'remote-clients'], ['技能', 'skill-sync'], ['GitHub', 'github-account'],
    ['模型', 'model-services'], ['范围授权', 'approval-effective'], ['纸感', 'visual-style'],
    ['密度', 'density'], ['Webhook', 'outbound-channels'], ['运行环境', 'runtime-environment'],
    ['API密钥', 'model-services'], ['模型中转', 'model-services'],
    ['推送订阅', 'notification-subscriptions'], ['自动通过', 'approval-profile'],
  ]) {
    console.log('Settings search: ' + query);
    await find.fill(query);
    if (query === 'API密钥' || query === '模型中转') {
      assert.equal(await page.locator('.settings-rail-nav').getByRole('button', { name: '模型服务', exact: true }).isVisible(), true, query);
    }
    if (query === '推送订阅') {
      assert.equal(await page.locator('.settings-rail-nav').getByRole('button', { name: '通知', exact: true }).isVisible(), true, query);
    }
    await find.press('Enter');
    await page.waitForFunction(setting => document.activeElement?.getAttribute('data-setting') === setting, id);
    const target = page.locator(`[data-setting="${id}"]`);
    assert.equal(await target.isVisible(), true, query);
    assert.ok(await target.evaluate(node => { const b = node.getBoundingClientRect(); return b.top >= 0 && b.top < innerHeight; }), query);
    if (id === 'runtime-environment') {
      assert.equal(await page.getByText('C:/fixture/environments', { exact: true }).isVisible(), true);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      await page.screenshot({ path: resolve(runtime.directory, 'environment-integration.png') });
      writeFileSync(resolve(runtime.directory, 'environment-geometry.json'), JSON.stringify(await target.evaluate(node => {
        const box = node.getBoundingClientRect(); return { viewport: { width: innerWidth, height: innerHeight }, target: { x: box.x, y: box.y, width: box.width, height: box.height }, horizontalOverflow: document.documentElement.scrollWidth > innerWidth };
      }), null, 2));
    }
    checks.push(`search:${query}`);
  }
  await find.fill('模型'); await find.press('Enter');
  await page.waitForFunction(() => document.activeElement?.getAttribute('data-setting') === 'model-services');
  await page.locator('.model-service-advanced summary').click();
  await page.getByRole('button', { name: '能力路由', exact: true }).click();
  await page.locator('[data-setting="model-routes"]').waitFor();
  await find.fill('模型'); await find.press('Enter');
  await page.waitForFunction(() => document.activeElement?.getAttribute('data-setting') === 'model-services');
  await page.getByRole('heading', { name: '模型服务', exact: true }).first().waitFor();
  assert.equal(await page.locator('[data-setting="model-routes"]').count(), 0);
  checks.push('repeat-search-restores-controlled-ai-tab');
  await find.fill(''); await find.press('Escape');
  await page.getByRole('button', { name: '操作审批', exact: true }).click();
  assert.equal(await page.locator('.notification-channels-card').count(), 0);
  await page.getByRole('button', { name: '管理通知', exact: true }).click();
  await page.getByRole('button', { name: '管理通道连接', exact: true }).click();
  assert.equal(await page.getByRole('tab', { name: '外部通知连接', exact: true }).getAttribute('aria-selected'), 'true');
  await page.getByRole('button', { name: '添加通道', exact: true }).click();
  const connectionDraft = page.getByRole('region', { name: '编辑通知通道', exact: true });
  assert.equal(await connectionDraft.isVisible(), true);
  assert.equal(await page.getByText('推送哪些事件', { exact: true }).count(), 0, 'connection editor does not duplicate subscription settings');
  await connectionDraft.getByLabel('名称', { exact: true }).fill('跨页未保存草稿');
  await connectionDraft.getByLabel('Webhook 地址').fill('https://notify.example.invalid/hook');
  await page.getByRole('button', { name: '通知订阅', exact: true }).click();
  const subscriptionDraft = page.getByRole('region', { name: '调整通知订阅', exact: true });
  assert.equal(await subscriptionDraft.isVisible(), true);
  assert.equal(await subscriptionDraft.getByText('跨页未保存草稿', { exact: true }).isVisible(), true);
  assert.equal(await page.getByText('未保存草稿已保留，可在「外部通知连接」或「通知订阅」继续编辑。', { exact: true }).isVisible(), true);
  await subscriptionDraft.getByRole('checkbox', { name: '定时协作结束', exact: true }).check();
  await page.screenshot({ path: resolve(runtime.directory, 'notification-subscription-draft.png') });
  await page.getByRole('button', { name: '管理通道连接', exact: true }).click();
  assert.equal(await connectionDraft.getByLabel('名称', { exact: true }).inputValue(), '跨页未保存草稿');
  assert.equal(await connectionDraft.getByLabel('Webhook 地址').inputValue(), 'https://notify.example.invalid/hook');
  await page.getByRole('button', { name: '通知订阅', exact: true }).click();
  assert.equal(await subscriptionDraft.getByRole('checkbox', { name: '定时协作结束', exact: true }).isChecked(), true);
  await subscriptionDraft.getByRole('button', { name: '取消', exact: true }).click();
  assert.equal(await page.getByRole('region', { name: '调整通知订阅', exact: true }).count(), 0);
  checks.push('notification-draft-survives-connections-and-subscriptions-navigation');
  await page.getByRole('button', { name: '数据与备份', exact: true }).click();
  await page.getByRole('tab', { name: '备份与恢复', exact: true }).click();
  const restoreTrigger = page.getByRole('button', { name: '从备份包恢复', exact: true });
  await restoreTrigger.click();
  const restoreDialog = page.getByRole('dialog', { name: '从备份包恢复？', exact: true });
  await restoreDialog.waitFor();
  assert.equal(await restoreDialog.getByRole('button', { name: '取消', exact: true }).evaluate(node => node === document.activeElement), true);
  await page.screenshot({ path: resolve(runtime.directory, 'backup-restore-confirmation.png') });
  await page.keyboard.press('Escape');
  await restoreDialog.waitFor({ state: 'hidden' });
  assert.equal(await restoreTrigger.evaluate(node => node === document.activeElement), true);
  checks.push('backup-restore-dialog-escape-and-focus-return');
  await page.setViewportSize({ width: 760, height: 520 });
  await page.getByRole('button', { name: '运行诊断', exact: true }).click();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  await find.fill('等待确认时间'); await find.press('Enter');
  await page.waitForFunction(() => document.activeElement?.getAttribute('data-setting') === 'approval-timeout');
  await page.screenshot({ path: resolve(runtime.directory, 'minimum-field-location.png') });
  checks.push('minimum-window-advanced-field-reachable');
  }
  await find.fill(''); await find.press('Escape');
  await page.waitForFunction(() => document.querySelectorAll('.settings-rail-nav button').length === 14);
  if (!craftOnly) {
    await page.setViewportSize({ width: 680, height: 520 });
    const categories = page.locator('.settings-rail-nav button');
    const compactSearch = await find.boundingBox();
    assert.ok(compactSearch.width >= 480, JSON.stringify(compactSearch));
    for (let index = 0; index < await categories.count(); index++) {
      const category = categories.nth(index);
      await category.click();
      assert.equal(await category.getAttribute('aria-current'), 'page');
    }
    await page.screenshot({ path: resolve(runtime.directory, 'settings-compact-all-categories.png') });
    checks.push('compact-search-full-width-and-all-fourteen-categories-pointer-reachable');
  }
  await page.emulateMedia({ reducedMotion: 'reduce' });
  const button = page.getByRole('button', { name: '运行诊断', exact: true });
  await button.focus();
  await page.keyboard.press('Tab');
  await page.keyboard.press('Shift+Tab');
  assert.equal(await button.evaluate(node => node === document.activeElement), true);
  assert.ok(await button.evaluate(node => parseFloat(getComputedStyle(node).outlineWidth) >= 2));
  assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--motion-control').trim()), '0ms');
  checks.push('keyboard-focus-and-reduced-motion');
  assert.deepEqual(errors, []);
  await page.setViewportSize({ width: 980, height: 720 });
  await find.fill(''); await find.press('Escape');
  await page.getByRole('button', { name: '外观', exact: true }).click();
  await page.screenshot({ path: resolve(runtime.directory, 'settings-categories.png') });
  const coverage = craftOnly ? 'keyboard-and-reduced-motion' : 'full-settings-catalog';
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: true, coverage, checks, errors }, null, 2));
  console.log(JSON.stringify({ passed: true, coverage, checks, evidence: runtime.directory }));
} catch (error) {
  await page.screenshot({ path: resolve(runtime.directory, 'failure.png') }).catch(() => {});
  const focus = await page.evaluate(() => { const node = document.activeElement; return node ? { tag: node.tagName, text: node.textContent?.slice(0, 100), outline: getComputedStyle(node).outline, shadow: getComputedStyle(node).boxShadow } : null; }).catch(() => null);
  writeFileSync(resolve(runtime.directory, 'failure.txt'), JSON.stringify({ error: String(error), checks, errors, focus }, null, 2));
  throw error;
} finally { await browser.close(); await server.close(); }
