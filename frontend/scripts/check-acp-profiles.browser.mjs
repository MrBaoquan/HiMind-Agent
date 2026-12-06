import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.ACP_PROFILES_EVIDENCE || resolve(root, '../target/acp-profiles-browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false, plugins: [react(), {
  name: 'acp-profiles-fixture', configureServer(vite) { vite.middlewares.use('/__acp', async (_request, response) => {
    response.setHeader('Content-Type', 'text/html');
    response.end(await vite.transformIndexHtml('/__acp', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/acp-profiles.tsx"></script></body></html>'));
  }); },
}], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const cases = [], errors = [];
const url = `http://127.0.0.1:${server.httpServer.address().port}/__acp`;
async function enter(page, kind, query = '') {
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${url}?case=${kind}${query}`);
  const tab = page.getByRole('tab', { name: '执行器', exact: true });
  await tab.click();
  await page.getByRole('tabpanel', { name: '执行器', exact: true }).waitFor();
  assert.equal(await tab.getAttribute('aria-selected'), 'true');
}
function geometry(page) { return page.evaluate(() => {
  const record = el => { const box = el.getBoundingClientRect(); return { left: box.left, right: box.right, width: box.width, clientWidth: el.clientWidth, scrollWidth: el.scrollWidth }; };
  const detail = document.querySelector('.acp-installation-details');
  const values = [...document.querySelectorAll('.acp-installation-details dd')];
  return { viewport: innerWidth, page: record(document.documentElement), detail: detail ? record(detail) : null,
    values: values.map(record), overflow: document.documentElement.scrollWidth > innerWidth + 1
      || (detail && detail.scrollWidth > detail.clientWidth + 1) || values.some(el => el.scrollWidth > el.clientWidth + 1) };
}); }
try {
  for (const width of [360, 1024]) {
    const theme = width === 360 ? 'dark' : 'light';
    const page = await browser.newPage({ viewport: { width, height: 850 }, colorScheme: theme, hasTouch: width === 360 });
    await enter(page, 'passive', '&onboarding');
    const directory = page.getByRole('region', { name: '对话执行器' });
    const workBuddy = directory.locator('article').filter({ hasText: 'WorkBuddy Code CLI' });
    const openCode = directory.locator('article').filter({ hasText: 'OpenCode' });
    for (const brand of ['codex', 'workbuddy']) {
      const logo = directory.locator(`img[src="/brand/executors/${brand}.svg"]`);
      const visual = await logo.evaluate(async img => {
        await img.decode();
        return { size: img.getBoundingClientRect().width, outline: getComputedStyle(img).outlineStyle };
      });
      assert.deepEqual(visual, { size: 22, outline: 'none' });
    }
    await workBuddy.getByText('命令行说明', { exact: true }).click();
    assert.equal(await workBuddy.locator('code').innerText(), 'codebuddy');
    assert.equal((await geometry(page)).overflow, false);
    await workBuddy.getByText('命令行说明', { exact: true }).click();
    await openCode.getByText('已发现 · 跟随桌面更新 · 2.4.4', { exact: true }).waitFor();
    assert.equal(await page.locator('.acp-advanced-profiles').getAttribute('open'), null);
    assert.deepEqual(await page.evaluate(() => window.fixtureActions), []);
    await workBuddy.getByRole('button', { name: '安装', exact: true }).click();
    await workBuddy.getByRole('button', { name: '安装中…', exact: true }).waitFor();
    assert.equal(await workBuddy.getByRole('button', { name: '安装中…', exact: true }).isDisabled(), true);
    await workBuddy.getByRole('button', { name: '登录 CLI', exact: true }).click();
    await workBuddy.getByRole('button', { name: '检查账号', exact: true }).click();
    await workBuddy.getByText('可用', { exact: true }).waitFor();
    assert.deepEqual(await page.evaluate(() => window.fixtureActions), ['install', 'login', 'check']);
    assert.equal((await geometry(page)).overflow, false);
    await page.screenshot({ path: resolve(evidence, `directory-${width}-${theme}.png`) });
    cases.push({ kind: 'onboarding', width, theme, actions: ['install', 'login', 'check'] });
    await page.close();
  }
  for (const width of [320, 360, 420, 768, 1024, 1440]) for (const theme of ['light', 'dark']) {
    const page = await browser.newPage({ viewport: { width, height: 900 }, colorScheme: theme });
    await enter(page, 'passive');
    const detail = page.locator('.acp-installation-details');
    assert.equal(await detail.getAttribute('open'), null);
    const summary = detail.locator('summary');
    await summary.focus(); await page.keyboard.press('Enter');
    assert.notEqual(await detail.getAttribute('open'), null);
    assert.equal(await detail.locator('.acp-installation-checks > div').count(), 7);
    assert.equal(await detail.locator('[data-state="not_probed"]').count(), 5);
    assert.match(await detail.innerText(), /引导程序/);
    assert.match(await detail.innerText(), /未测得/);
    assert.ok(!(await detail.innerText()).includes('legacy-version-not-detected'));
    assert.equal(await page.locator('.acp-profile-reason').evaluate(el => el.classList.contains('acp-profile-note')), true);
    const bounds = await geometry(page); assert.equal(bounds.overflow, false, JSON.stringify(bounds));
    await detail.getByText('解析路径', { exact: true }).scrollIntoViewIfNeeded();
    await page.screenshot({ path: resolve(evidence, `passive-${width}-${theme}.png`) });
    assert.deepEqual(await page.evaluate(() => window.fixtureActions), []);
    await summary.focus(); await page.keyboard.press('Space');
    assert.equal(await detail.getAttribute('open'), null);
    assert.equal(await summary.evaluate(el => el === document.activeElement), true);
    cases.push({ kind: 'passive', width, theme, layers: 7, not_probed: 5, actions: 0, geometry: bounds }); await page.close();
  }
  for (const [kind, label] of [['missing', '程序未找到'], ['initialized', '握手通过'], ['timeout', '握手失败'], ['spawn', '启动失败'], ['invalid-policy', '配置异常'], ['disabled', '已停用'], ['legacy', '待验证'], ['malformed', '待验证'], ['wrong-instance', '待验证'], ['unknown-reason', '启动项可用'], ['no-version', '握手通过']]) {
    const page = await browser.newPage({ viewport: { width: 360, height: 900 } }); await enter(page, kind);
    const row = page.locator('.acp-profile-row'); assert.equal(await row.locator(':scope > .pill').innerText(), label);
    const detail = row.locator('.acp-installation-details'); await detail.locator('summary').click();
    const body = await detail.innerText(); assert.ok(!body.includes('PRIVATE_ERROR_NOT_FOR_DISPLAY'));
    if (['legacy', 'malformed', 'wrong-instance'].includes(kind)) assert.match(body, /未提供有效安装诊断/);
    if (kind === 'initialized') { assert.match(body, /actual-2.0/); assert.match(body, /configured-1.0/); }
    if (['timeout', 'spawn', 'no-version'].includes(kind)) assert.match(body, /未测得/);
    if (kind === 'timeout') assert.match(body, /协议握手超时/);
    if (kind === 'missing') assert.match(body, /未解析/);
    if (kind === 'disabled') assert.equal(await detail.getByRole('button', { name: '检查启动与握手', exact: true }).isDisabled(), true);
    if (['missing', 'timeout', 'spawn', 'invalid-policy'].includes(kind)) assert.equal(await row.locator('.acp-profile-note').count(), 0);
    const bounds = await geometry(page); assert.equal(bounds.overflow, false, JSON.stringify(bounds));
    assert.deepEqual(await page.evaluate(() => window.fixtureActions), []);
    if (['legacy', 'malformed', 'wrong-instance'].includes(kind)) await detail.locator('summary').scrollIntoViewIfNeeded();
    else await detail.locator('dt', { hasText: kind === 'timeout' ? '协议握手' : '检查时间' }).first().scrollIntoViewIfNeeded();
    await page.screenshot({ path: resolve(evidence, `${kind}-360.png`) });
    cases.push({ kind, label, actions: 0, geometry: bounds }); await page.close();
  }
  const empty = await browser.newPage({ viewport: { width: 360, height: 900 } }); await enter(empty, 'empty');
  await empty.getByText('接入运行环境后，工作流的 AI 步骤就能选它执行', { exact: true }).waitFor();
  assert.equal(await empty.locator('.acp-installation-details').count(), 0); assert.deepEqual(await empty.evaluate(() => window.fixtureActions), []);
  assert.equal((await geometry(empty)).overflow, false); cases.push({ kind: 'empty', actions: 0 }); await empty.close();
  for (const kind of ['initialized', 'timeout', 'spawn', 'error', 'wrong-instance', 'stale', 'cleanup-failed', 'refresh']) {
    const page = await browser.newPage({ viewport: { width: 360, height: 900 } }); await enter(page, 'passive');
    const detail = page.locator('.acp-installation-details'); await detail.locator('summary').click();
    assert.deepEqual(await page.evaluate(() => window.fixtureActions), []);
    await detail.getByRole('button', { name: '检查启动与握手', exact: true }).click();
    const busy = detail.getByRole('button', { name: '正在检查…', exact: true }); await busy.waitFor();
    assert.equal(await busy.isDisabled(), true);
    assert.equal(await page.getByRole('button', { name: '编辑 诊断示例', exact: true }).isDisabled(), true);
    assert.deepEqual(await page.evaluate(() => window.fixtureActions), ['probe:acp.diagnostic']);
    // The disabled native button cannot dispatch a duplicate invocation.
    await busy.evaluate(el => el.click());
    if (kind === 'stale') {
      await page.evaluate(() => window.setInstallationCase('missing'));
      await page.locator('.acp-profile-row > .pill').filter({ hasText: '程序未找到' }).waitFor();
    }
    await page.evaluate(kind => window.completeProbe(['stale', 'refresh'].includes(kind) ? 'initialized' : kind), kind);
    await detail.getByRole('button', { name: '检查启动与握手', exact: true }).waitFor();
    if (kind === 'refresh') {
      assert.equal(await page.locator('.acp-profile-row > .pill').innerText(), '握手通过');
      assert.match(await detail.innerText(), /actual-2.0/);
      await page.evaluate(() => { window.fixtureSnapshotLabels.length = 0; window.setInstallationCase('missing'); });
      await page.waitForFunction(() => window.fixtureSnapshotLabels.length === 1);
      assert.deepEqual(await page.evaluate(() => window.fixtureSnapshotLabels), [['程序未找到']]);
    }
    const body = await detail.innerText(); assert.ok(!body.includes('PRIVATE_PROBE_ERROR'));
    if (['error', 'wrong-instance', 'cleanup-failed'].includes(kind)) {
      await detail.getByRole('alert').waitFor();
      assert.match(await detail.getByRole('alert').innerText(), kind === 'cleanup-failed' ? /检查进程退出未确认/ : /本次检查未完成/);
      assert.equal(await page.locator('.acp-profile-row > .pill').innerText(), '启动项可用');
    } else {
      const label = { initialized: '握手通过', timeout: '握手失败', spawn: '启动失败', stale: '程序未找到', refresh: '程序未找到' }[kind];
      assert.equal(await page.locator('.acp-profile-row > .pill').innerText(), label);
      assert.equal(await detail.getByRole('alert').count(), 0);
    }
    if (kind === 'initialized') { assert.match(body, /actual-2.0/); assert.match(body, /configured-1.0/); }
    if (['stale', 'refresh'].includes(kind)) { assert.ok(!body.includes('actual-2.0')); assert.match(body, /未解析/); }
    assert.deepEqual(await page.evaluate(() => window.fixtureActions), ['probe:acp.diagnostic']);
    const bounds = await geometry(page); assert.equal(bounds.overflow, false, JSON.stringify(bounds));
    await detail.locator('summary').scrollIntoViewIfNeeded(); await page.screenshot({ path: resolve(evidence, `explicit-${kind}-360.png`) });
    cases.push({ kind: `explicit-${kind}`, probe_calls: 1, mutations: 0, models: 0, geometry: bounds,
      ...(kind === 'refresh' ? { first_snapshot_labels: await page.evaluate(() => window.fixtureSnapshotLabels) } : {}) }); await page.close();
  }
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', cases, errors, models: 0, installed: false, e2e_completed: false }, null, 2));
  console.log(`ACP installation fixture passed: ${cases.length} cases; no model/configuration actions`);
} catch (error) {
  writeFileSync(resolve(evidence, 'failure.json'), JSON.stringify({ kind: 'browser-fixture-only', completed_cases: cases, errors, error: String(error), stack: error.stack }, null, 2));
  throw error;
} finally { await browser.close(); await server.close(); }
