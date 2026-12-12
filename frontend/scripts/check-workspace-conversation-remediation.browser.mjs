import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { executorTrigger, selectExecutor, showOpenCodeConfig } from './fixtures/conversation-controls.mjs';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('../', import.meta.url));
const evidence = process.env.REMEDIATION_EVIDENCE || resolve(root, '../target/workspace-conversation-remediation');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, configFile: false, cacheDir: resolve(evidence, 'vite-cache'), plugins: [react(), {
  name: 'workspace-conversation-remediation', configureServer(vite) {
    vite.middlewares.use('/__remediation', async (_, response) => {
      response.setHeader('Content-Type', 'text/html');
      response.end(await vite.transformIndexHtml('/__remediation', '<!doctype html><html lang="zh"><head><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>'));
    });
  },
}], server: { host: '127.0.0.1', port: 0 } });
const checks = [], geometry = [], errors = [];
let browser;
async function dialogGeometry(page, width, theme) {
  const measured = await page.getByRole('dialog').evaluate(dialog => {
    const box = element => {
      const rect = element.getBoundingClientRect(), css = getComputedStyle(element);
      const paddingLeft = parseFloat(css.paddingLeft), paddingRight = parseFloat(css.paddingRight);
      return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, paddingLeft, paddingRight,
        contentLeft: rect.left + paddingLeft + parseFloat(css.borderLeftWidth), contentRight: rect.right - paddingRight - parseFloat(css.borderRightWidth), scrollWidth: element.scrollWidth, clientWidth: element.clientWidth };
    };
    return { dialog: box(dialog), background: getComputedStyle(dialog).backgroundColor, color: getComputedStyle(dialog).color, head: box(dialog.querySelector('.modal-head')), body: box(dialog.querySelector('.conversation-folder-body')), footer: box(dialog.querySelector('.modal-actions')),
      controls: [...dialog.querySelectorAll('button,input,select')].map(element => ({ ...box(element), hit: element.contains(document.elementFromPoint(...[element.getBoundingClientRect()].flatMap(r => [r.left + r.width / 2, r.top + r.height / 2]))) })), documentWidth: document.documentElement.scrollWidth };
  });
  geometry.push({ width, theme, ...measured });
  assert.equal(measured.background, theme === 'dark' ? 'rgb(34, 33, 40)' : 'rgb(255, 255, 255)');
  assert.equal(measured.color, theme === 'dark' ? 'rgb(242, 241, 247)' : 'rgb(25, 25, 33)');
  for (const side of ['contentLeft', 'contentRight']) {
    assert.ok(Math.abs(measured.head[side] - measured.body[side]) <= 1, 'header and body content edges align');
    assert.ok(Math.abs(measured.footer[side] - measured.body[side]) <= 1, 'footer and body content edges align');
  }
  assert.equal(measured.body.paddingLeft, 16); assert.equal(measured.body.paddingRight, 16);
  assert.equal(measured.documentWidth, width);
  assert.ok(measured.body.scrollWidth <= measured.body.clientWidth + 1);
  for (const control of measured.controls) assert.ok(control.hit && control.left >= 0 && control.right <= width);
  await page.screenshot({ path: resolve(evidence, `folder-${width}-${theme}.png`) });
}
try {
  await server.listen();
  browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
  const base = `http://127.0.0.1:${server.httpServer.address().port}/__remediation`;
  for (const width of [1440, 320]) {
    const context = await browser.newContext({ viewport: { width, height: 900 }, reducedMotion: 'reduce' });
    const page = await context.newPage();
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(base + '?unified-entry&target=home&empty-registry');
    await page.getByRole('button', { name: '打开文件夹', exact: true }).click();
    const dialog = page.getByRole('dialog');
    await dialog.getByRole('textbox', { name: '项目名称' }).fill('直接开始的项目');
    for (const theme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme: theme });
      await page.waitForFunction(expected => getComputedStyle(document.querySelector('.conversation-folder-dialog')).backgroundColor === expected, theme === 'dark' ? 'rgb(34, 33, 40)' : 'rgb(255, 255, 255)');
      await dialogGeometry(page, width, theme);
    }
    await page.keyboard.press('Escape');
    assert.equal(await dialog.count(), 0);
    assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-register-input')), null, 'cancel never registers');
    await page.getByRole('button', { name: '打开文件夹', exact: true }).click();
    await dialog.getByRole('button', { name: '关联并打开对话' }).click();
    await page.getByRole('textbox', { name: '消息', exact: true }).waitFor();
    if (width >= 1024) {
      await page.getByRole('button', { name: '我的项目', exact: true }).waitFor();
      assert.equal(await page.getByRole('button', { name: '我的项目', exact: true }).getAttribute('aria-current'), 'location');
    } else assert.equal(await page.getByRole('combobox', { name: '项目', exact: true }).inputValue(), 'new-project');
    if (width <= 560) await page.getByLabel('项目与目录', { exact: true }).click();
    assert.equal(await page.getByRole('combobox', { name: '对话目录', exact: true }).inputValue(), 'C:/新目录/我的项目');
    assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-last-create-input')), null, 'opening a folder never starts an executor');
    checks.push(`direct-folder-create-and-cancel-${width}`);
    await context.close();
  }
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(base + '?unified-entry&target=home&registered-folder');
  await page.getByLabel('项目操作', { exact: true }).click();
  await page.locator('.conversation-project-menu').getByRole('button', { name: '打开文件夹', exact: true }).click();
  await page.getByRole('textbox', { name: '消息', exact: true }).waitFor();
  assert.equal(await page.getByRole('dialog').count(), 0);
  assert.match(await page.getByRole('combobox', { name: '对话目录' }).inputValue(), /已有子目录$/);
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-register-input')), null);
  checks.push('registered-folder-reuses-project-without-duplicate');
  await context.close();
  const errorContext = await browser.newContext();
  const errorPage = await errorContext.newPage();
  await errorPage.goto(base + '?unified-entry&target=home&empty-registry&registration-conflict');
  await errorPage.getByRole('button', { name: '打开文件夹', exact: true }).click();
  await errorPage.getByRole('dialog').getByRole('button', { name: '关联并打开对话' }).click();
  await errorPage.getByRole('dialog').getByRole('alert').waitFor();
  assert.equal(await errorPage.getByRole('textbox', { name: '项目名称' }).inputValue(), '我的项目');
  checks.push('registration-conflict-keeps-editable-input');
  await errorContext.close();
  const failedContext = await browser.newContext({ viewport: { width: 320, height: 680 }, colorScheme: 'dark', reducedMotion: 'reduce' });
  const failedPage = await failedContext.newPage();
  await failedPage.goto(base + '?shell-entry&v03-fresh&catalog-error');
  await failedPage.getByRole('button', { name: '返回对话', exact: true }).click();
  await failedPage.getByRole('alert').filter({ hasText: '会话存储升级失败' }).waitFor();
  assert.equal(await failedPage.getByText(/还没有对话/).count(), 0);
  const draft = failedPage.getByRole('textbox', { name: '消息', exact: true });
  await draft.fill('读取失败时保留的草稿'); await draft.press('Enter');
  assert.equal(await failedPage.evaluate(() => sessionStorage.getItem('fixture-last-create-input')), null);
  const failedSend = failedPage.getByRole('button', { name: '发送', exact: true });
  assert.equal(await failedSend.isDisabled(), true);
  const failurePosition = await failedSend.boundingBox();
  const feedbackStyle = await failedPage.locator('.conversation-composer-feedback').evaluate(node => {
    const alarm = node.querySelector('.workspace-feedback');
    const retry = node.querySelector('button');
    const details = node.querySelector('summary');
    const pixels = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
    const luminance = color => {
      pixels.clearRect(0, 0, 1, 1);
      pixels.fillStyle = color;
      pixels.fillRect(0, 0, 1, 1);
      const [red, green, blue] = pixels.getImageData(0, 0, 1, 1).data;
      return [red, green, blue].map(value => value / 255).map(value => value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4)
        .reduce((sum, value, index) => sum + value * [.2126, .7152, .0722][index], 0);
    };
    const contrast = (text, background) => {
      const l = [luminance(text), luminance(background)];
      return (Math.max(...l) + .05) / (Math.min(...l) + .05);
    };
    return { retry: contrast(getComputedStyle(retry).color, getComputedStyle(retry).backgroundColor),
      details: contrast(getComputedStyle(details).color, getComputedStyle(alarm).backgroundColor) };
  });
  assert.ok(feedbackStyle.retry >= 4.5 && feedbackStyle.details >= 4.5, JSON.stringify(feedbackStyle));
  await failedPage.screenshot({ path: resolve(evidence, 'dark-320-catalog-error.png') });
  await failedPage.getByRole('button', { name: '重新读取', exact: true }).click();
  await failedPage.getByRole('button', { name: '发送', exact: true }).waitFor({ state: 'visible' });
  await failedPage.waitForFunction(() => !document.querySelector('button[aria-label="发送"]').disabled);
  assert.equal(await draft.inputValue(), '读取失败时保留的草稿');
  const recoveredPosition = await failedSend.boundingBox();
  assert.ok(Math.abs(failurePosition.y - recoveredPosition.y) <= 1, 'retry keeps the send button at the same height');
  geometry.push({ catalogError: { feedbackStyle, failurePosition, recoveredPosition } });
  checks.push('catalog-failure-keeps-draft-and-blocks-create-until-retry');
  await failedContext.close();
  const delayed = await browser.newPage({ viewport: { width: 1280, height: 820 } });
  await delayed.addInitScript(() => {
    const session = (session_id, runtime_provider) => ({ session_id, runtime_provider,
      workspace_ref: 'C:/fixture/项目目录', project_id: 'fixture-project', provider_session_id: session_id });
    if (!localStorage.getItem('managed-conversation-browser-backend')) {
      localStorage.setItem('managed-conversation-browser-backend', JSON.stringify({
        sessions: [session('managed:retired', 'himind.builtin'), session('managed:recent', 'personal.codex')],
        organization: { 'managed:retired': { title: '退役记录' }, 'managed:recent': { title: '可继续的开发' } },
        events: [], receipts: {}, interrupted: [],
      }));
      localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({ version: 1, selectedSessionId: 'managed:retired', drafts: {}, reading: {} }));
    }
  });
  await delayed.goto(base + '?workspace-entry&hold-catalog');
  const delayedNav = delayed.getByRole('navigation', { name: '主导航', exact: true });
  await delayedNav.getByRole('button', { name: '工作', exact: true }).click();
  await delayed.getByRole('navigation', { name: '工作导航', exact: true }).getByRole('button', { name: '对话', exact: true }).click();
  const firstDraft = delayed.getByRole('textbox', { name: '消息', exact: true });
  await firstDraft.fill('历史尚未返回时写的草稿');
  const firstSend = delayed.getByRole('button', { name: '发送', exact: true });
  assert.equal(await firstSend.isDisabled(), true);
  const checkingPosition = await firstSend.boundingBox();
  assert.equal(await delayedNav.getByRole('button', { name: '项目', exact: true }).isVisible(), true);
  await delayed.getByText('读取对话…', { exact: true }).waitFor();
  await delayed.evaluate(() => window.dispatchEvent(new Event('fixture-release-catalog')));
  const recent = delayed.locator('.conversation-session-link').filter({ hasText: '可继续的开发' });
  await recent.waitFor();
  const readyPosition = await firstSend.boundingBox();
  assert.ok(Math.abs(checkingPosition.y - readyPosition.y) <= 1 && Math.abs(checkingPosition.x - readyPosition.x) <= 1);
  geometry.push({ catalogLoading: { checkingPosition, readyPosition } });
  assert.equal(await recent.getAttribute('aria-pressed'), 'false', 'a late list cannot replace an edited draft');
  assert.equal(await delayed.getByRole('button', { name: /退役记录/ }).count(), 0);
  const external = delayed.getByRole('button', { name: '外部历史', exact: true });
  await external.click();
  const externalDialog = delayed.getByRole('dialog', { name: '外部会话历史' });
  await externalDialog.waitFor();
  const externalGeometry = await externalDialog.evaluate(node => {
    const inset = el => {
      const rect = el.getBoundingClientRect(), style = getComputedStyle(el);
      return [rect.left + parseFloat(style.paddingLeft), rect.right - parseFloat(style.paddingRight)];
    };
    const header = node.querySelector('.modal-head');
    const body = node.querySelector('.workspace-session-history');
    return { head: inset(header), body: inset(body), close: header.querySelector('button').getBoundingClientRect().right,
      border: getComputedStyle(node).borderLeftWidth, radius: getComputedStyle(node).borderTopLeftRadius };
  });
  assert.equal(externalGeometry.border, '1px');
  assert.ok(parseFloat(externalGeometry.radius) > 0);
  for (const side of [0, 1]) assert.ok(Math.abs(externalGeometry.head[side] - externalGeometry.body[side]) <= 1);
  assert.ok(Math.abs(externalGeometry.close - externalGeometry.head[1]) <= 1);
  geometry.push({ externalHistory: externalGeometry });
  assert.equal(await delayed.evaluate(() => sessionStorage.getItem('fixture-external-history-read')), 'true');
  await delayed.keyboard.press('Escape');
  await delayed.getByRole('dialog', { name: '外部会话历史' }).waitFor({ state: 'detached' });
  assert.equal(await external.evaluate(node => node === document.activeElement), true);
  await delayedNav.getByRole('button', { name: '工作', exact: true }).click();
  await delayed.getByRole('navigation', { name: '工作导航', exact: true }).getByRole('button', { name: '协作任务', exact: true }).click();
  await delayed.getByRole('navigation', { name: '工作导航', exact: true }).getByRole('button', { name: '对话', exact: true }).click();
  assert.equal(await firstDraft.inputValue(), '历史尚未返回时写的草稿');
  await recent.click();
  await delayed.getByRole('heading', { name: '可继续的开发' }).waitFor();
  await delayed.getByRole('button', { name: '新建对话', exact: true }).click();
  assert.equal(await firstDraft.inputValue(), '历史尚未返回时写的草稿');
  await delayed.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '消息');
  assert.equal(await delayed.evaluate(() => sessionStorage.getItem('fixture-last-create-input')), null, 'new conversation opens a draft without starting an executor');
  await delayed.screenshot({ path: resolve(evidence, 'conversation-entry-draft-1280.png') });
  checks.push('startup-keeps-typed-draft-with-delayed-catalog-and-warm-navigation');
  checks.push('external-history-route-returns-focus-without-replacing-draft');
  await delayed.close();
  const chooser = await browser.newPage({ viewport: { width: 320, height: 680 } });
  await chooser.goto(base + '?unified-entry&target=home&multiple-projects&visual-only');
  await chooser.getByRole('searchbox', { name: '搜索对话', exact: true }).waitFor();
  await chooser.getByRole('button', { name: '返回对话', exact: true }).click();
  const projectPicker = chooser.getByRole('combobox', { name: '项目', exact: true });
  await projectPicker.waitFor();
  assert.equal(await projectPicker.inputValue(), '', 'several projects require an explicit choice');
  await projectPicker.selectOption('other-project');
  await chooser.getByRole('textbox', { name: '消息', exact: true }).waitFor();
  assert.equal(await chooser.getByRole('button', { name: '返回对话', exact: true }).count(), 0, 'explicit project choice opens its draft directly');
  const narrow = await chooser.evaluate(() => {
    const box = selector => {
      const element = document.querySelector(selector);
      if (!element) return null;
      const { left, right, top, bottom, height } = element.getBoundingClientRect();
      const style = getComputedStyle(element);
      return { left, right, top, bottom, height, padding: [style.paddingLeft, style.paddingRight] };
    };
    return { width: innerWidth, documentWidth: document.documentElement.scrollWidth,
      header: box('.conversation-session-row'), composer: box('.workspace-conversation-compose'), transcript: box('.workspace-conversation-transcript'),
      newAction: box('.conversation-new') };
  });
  assert.equal(narrow.documentWidth, 320);
  if (narrow.newAction && narrow.header) {
    assert.ok(narrow.newAction.right <= 320 && narrow.newAction.top >= narrow.header.top
      && narrow.newAction.bottom <= narrow.header.bottom && narrow.header.height <= 50);
  }
  assert.ok(Math.abs(narrow.composer.left - narrow.transcript.left) <= 1 && Math.abs(narrow.composer.right - narrow.transcript.right) <= 1);
  geometry.push({ narrowConversation: narrow });
  await chooser.screenshot({ path: resolve(evidence, 'conversation-entry-draft-320.png') });
  const directoryMenu = chooser.getByLabel('项目与目录', { exact: true });
  await directoryMenu.click();
  const directory = await chooser.getByRole('combobox', { name: '对话目录', exact: true }).boundingBox();
  assert.ok(directory && directory.x >= 0 && directory.x + directory.width <= 320);
  await chooser.keyboard.press('Escape');
  assert.equal(await directoryMenu.evaluate(node => node === document.activeElement), true);
  await selectExecutor(chooser, 'acp.opencode');
  await showOpenCodeConfig(chooser);
  const draftConfig = chooser.getByRole('region', { name: 'OpenCode 运行配置', exact: true });
  await draftConfig.waitFor();
  await chooser.keyboard.press('Escape');
  assert.equal(await executorTrigger(chooser).evaluate(node => node === document.activeElement), true);
  await chooser.setViewportSize({ width: 360, height: 680 });
  await chooser.getByRole('button', { name: '对话列表', exact: true }).click();
  const narrowExternal = chooser.getByRole('button', { name: '外部历史', exact: true });
  await narrowExternal.click();
  const emptyExternal = chooser.getByRole('dialog', { name: '外部会话历史' }).getByText('暂无已关联的会话', { exact: true });
  await emptyExternal.waitFor();
  assert.ok(await emptyExternal.evaluate(node => {
    const { left, top, width, height } = node.getBoundingClientRect();
    return node.contains(document.elementFromPoint(left + width / 2, top + height / 2));
  }), 'the narrow external history opens tall enough to show the empty state without scrolling');
  await chooser.screenshot({ path: resolve(evidence, 'external-history-360.png') });
  await chooser.keyboard.press('Escape');
  assert.ok(await narrowExternal.evaluate(node => node === document.activeElement));
  await chooser.getByRole('button', { name: '返回对话', exact: true }).click();
  checks.push('ambiguous-project-is-explicit-and-320px-header-and-composer-fit');
  await chooser.close();
  for (const width of [1440, 320]) {
    const context = await browser.newContext({ viewport: { width, height: 900 } });
    const page = await context.newPage();
    await page.goto(base + '?shell-entry');
    const main = page.getByRole('navigation', { name: '主导航', exact: true });
    const navigationDrawer = page.getByRole('dialog', { name: '主导航', exact: true });
    const openNavigation = async () => {
      await page.getByRole('button', { name: '主导航', exact: true }).click();
      await navigationDrawer.waitFor();
    };
    await openNavigation();
    assert.equal(await main.getByRole('button').count(), 4);
    await navigationDrawer.getByRole('button', { name: '工作', exact: true }).click();
    for (const [primary, group, labels] of [
      ['工作', '工作导航', ['最近工作', '对话', '协作任务', '交付物', '微信']],
      ['自动化', '自动化导航', ['工作流', '定时计划']],
      ['扩展', '扩展导航', ['能力库', '市场', '开发工作区']],
    ]) {
      if (width === 320) await openNavigation();
      await main.getByRole('button', { name: primary, exact: true }).click();
      const tabs = page.getByRole('navigation', { name: group, exact: true });
      assert.deepEqual(await tabs.getByRole('button').allTextContents(), labels);
      for (const label of labels) {
        await tabs.getByRole('button', { name: label, exact: true }).click();
        assert.equal(await tabs.getByRole('button', { name: label, exact: true }).getAttribute('aria-current'), 'page');
        if (width === 320) await openNavigation();
        assert.equal(await main.getByRole('button', { name: primary, exact: true }).getAttribute('aria-current'), 'page');
        if (width === 320) await page.keyboard.press('Escape');
      }
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    }
    await page.screenshot({ path: resolve(evidence, `navigation-groups-${width}.png`) });
    await page.getByRole('button', { name: /^待处理，/ }).click();
    assert.equal(await page.getByRole('button', { name: /^待处理，/ }).getAttribute('aria-current'), 'page');
    checks.push(`four-primary-items-all-context-destinations-and-global-inbox-${width}`);
    await context.close();
  }
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', checks, geometry, errors }, null, 2));
  console.log(`Workspace conversation remediation: ${checks.length} scenarios passed`);
} catch (error) {
  writeFileSync(resolve(evidence, 'failure.json'), JSON.stringify({ checks, geometry, errors, error: error.stack }, null, 2));
  throw error;
} finally { await browser?.close(); await server.close(); }
