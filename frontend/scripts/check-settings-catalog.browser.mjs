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
  await page.getByRole('button', { name: '通知', exact: true }).click();
  const subscriptionCard = page.locator('.notification-subscriptions-card');
  await subscriptionCard.waitFor();
  const emptyState = subscriptionCard.locator('.notification-channels-empty');
  const addConnection = emptyState.getByRole('button', { name: '添加通知连接', exact: true });
  assert.equal(await addConnection.isVisible(), true);
  const notificationGeometry = await subscriptionCard.evaluate(card => {
    const cardBox = card.getBoundingClientRect();
    const heading = card.querySelector('.notification-channels-heading');
    const empty = card.querySelector('.notification-channels-empty');
    const headingBox = heading.getBoundingClientRect();
    const emptyBox = empty.getBoundingClientRect();
    const messageBox = empty.querySelector('span').getBoundingClientRect();
    const action = empty.querySelector('button').getBoundingClientRect();
    const style = getComputedStyle(card);
    const contentLeft = cardBox.left + parseFloat(style.borderLeftWidth) + parseFloat(style.paddingLeft);
    const contentRight = cardBox.right - parseFloat(style.borderRightWidth) - parseFloat(style.paddingRight);
    const actionGap = action.left - messageBox.right;
    return {
      card: { x: cardBox.x, y: cardBox.y, width: cardBox.width, height: cardBox.height },
      padding: { left: parseFloat(style.paddingLeft), right: parseFloat(style.paddingRight) },
      expected: { contentInset: 16, copyActionGap: 12 },
      deltas: {
        headingLeft: headingBox.left - contentLeft,
        emptyLeft: emptyBox.left - contentLeft,
        emptyRight: contentRight - emptyBox.right,
        copyActionGap: actionGap - 12,
      },
      heading: { x: headingBox.x, y: headingBox.y, width: headingBox.width, height: headingBox.height },
      empty: { x: emptyBox.x, y: emptyBox.y, width: emptyBox.width, height: emptyBox.height },
      message: { x: messageBox.x, y: messageBox.y, width: messageBox.width, height: messageBox.height },
      action: { x: action.x, y: action.y, width: action.width, height: action.height },
    };
  });
  assert.ok(notificationGeometry.padding.left >= 12 && notificationGeometry.padding.right >= 12, JSON.stringify(notificationGeometry));
  assert.ok(notificationGeometry.empty.height < 80, JSON.stringify(notificationGeometry));
  assert.ok(Math.abs(notificationGeometry.action.y - notificationGeometry.empty.y) < 20, JSON.stringify(notificationGeometry));
  assert.ok(notificationGeometry.action.x >= notificationGeometry.message.x + notificationGeometry.message.width, JSON.stringify(notificationGeometry));
  assert.ok(notificationGeometry.action.x - (notificationGeometry.message.x + notificationGeometry.message.width) < 32, JSON.stringify(notificationGeometry));
  assert.ok(Math.abs(notificationGeometry.deltas.headingLeft) <= 1, JSON.stringify(notificationGeometry));
  assert.ok(Math.abs(notificationGeometry.deltas.emptyLeft) <= 1 && Math.abs(notificationGeometry.deltas.emptyRight) <= 1, JSON.stringify(notificationGeometry));
  assert.ok(Math.abs(notificationGeometry.deltas.copyActionGap) <= 2, JSON.stringify(notificationGeometry));
  await page.screenshot({ path: resolve(runtime.directory, 'notification-empty-layout.png') });
  checks.push('notification-empty-state-action-adjacent-with-even-card-insets');
  await addConnection.click();
  await page.getByRole('tab', { name: '外部通知连接', exact: true }).waitFor();
  checks.push('notification-empty-state-action-opens-connection-entry');
  await page.evaluate(() => {
    window.desktopFixtureNotificationChannels = [{
      id: 'fixture-notification-channel', kind: 'dingtalk', label: '研发通知群', enabled: true,
      events: ['approval.requested', 'run.failed'], min_risk: '', configured: true,
    }];
  });
  await page.getByRole('button', { name: '通知', exact: true }).click();
  const populatedCard = page.locator('.notification-subscriptions-card');
  await populatedCard.locator('.notification-channel-row').waitFor();
  const populatedNotificationGeometry = await populatedCard.evaluate(card => {
    const cardBox = card.getBoundingClientRect();
    const row = card.querySelector('.notification-channel-row');
    const rowBox = row.getBoundingClientRect();
    const style = getComputedStyle(card);
    return {
      card: { x: cardBox.x, y: cardBox.y, width: cardBox.width, height: cardBox.height },
      row: { x: rowBox.x, y: rowBox.y, width: rowBox.width, height: rowBox.height },
      padding: { left: parseFloat(style.paddingLeft), right: parseFloat(style.paddingRight) },
    };
  });
  assert.ok(populatedNotificationGeometry.padding.left >= 12 && populatedNotificationGeometry.padding.right >= 12, JSON.stringify(populatedNotificationGeometry));
  assert.ok(populatedNotificationGeometry.row.x > populatedNotificationGeometry.card.x + populatedNotificationGeometry.padding.left - 2, JSON.stringify(populatedNotificationGeometry));
  await page.screenshot({ path: resolve(runtime.directory, 'notification-populated-layout.png') });
  checks.push('notification-populated-list-retains-card-insets');
  await page.evaluate(() => { window.desktopFixtureNotificationChannels = []; });
  await page.getByRole('button', { name: '操作审批', exact: true }).click();
  const approvalGeometry = await page.locator('.approval-settings-card').evaluate(card => {
    const actual = card.querySelector('[data-setting="approval-effective"]');
    const timeout = card.querySelector('.approval-timeout-row');
    const actions = [...timeout.querySelectorAll('[role="radio"]')];
    const actualBox = actual.getBoundingClientRect();
    const timeoutBox = timeout.getBoundingClientRect();
    const actionBoxes = actions.map(node => node.getBoundingClientRect());
    const label = timeout.querySelector(':scope > div:first-child');
    const choices = timeout.querySelector('.approval-timeout-options');
    const labelBox = label.getBoundingClientRect();
    const choicesBox = choices.getBoundingClientRect();
    return {
      actual: { x: actualBox.x, y: actualBox.y, width: actualBox.width, height: actualBox.height },
      timeout: { x: timeoutBox.x, y: timeoutBox.y, width: timeoutBox.width, height: timeoutBox.height },
      timeoutLabel: { x: labelBox.x, y: labelBox.y, width: labelBox.width, height: labelBox.height },
      choices: { x: choicesBox.x, y: choicesBox.y, width: choicesBox.width, height: choicesBox.height },
      padding: { left: parseFloat(getComputedStyle(timeout).paddingLeft), right: parseFloat(getComputedStyle(timeout).paddingRight) },
      expected: { horizontalInset: 16 },
      deltas: { labelLeft: labelBox.left - timeoutBox.left - 16, choicesRight: timeoutBox.right - 16 - choicesBox.right },
      actionRects: actionBoxes.map(box => ({ x: box.x, y: box.y, width: box.width, height: box.height })),
      viewport: { width: innerWidth, height: innerHeight },
    };
  });
  assert.ok(approvalGeometry.actual.height < 140, JSON.stringify(approvalGeometry));
  assert.ok(approvalGeometry.timeout.height < 100, JSON.stringify(approvalGeometry));
  assert.ok(Math.max(...approvalGeometry.actionRects.map(box => box.y)) - Math.min(...approvalGeometry.actionRects.map(box => box.y)) < 4, JSON.stringify(approvalGeometry));
  assert.equal(approvalGeometry.padding.left, 16, JSON.stringify(approvalGeometry));
  assert.equal(approvalGeometry.padding.right, 16, JSON.stringify(approvalGeometry));
  assert.ok(Math.abs(approvalGeometry.deltas.labelLeft) <= 1 && Math.abs(approvalGeometry.deltas.choicesRight) <= 1, JSON.stringify(approvalGeometry));
  await page.screenshot({ path: resolve(runtime.directory, 'approval-compact-layout.png') });
  await page.locator('[data-setting="approval-profile"] [data-tone="danger"]').waitFor();
  writeFileSync(resolve(runtime.directory, 'settings-layout-geometry.json'), JSON.stringify({ notification: notificationGeometry, approval: approvalGeometry }, null, 2));
  checks.push('approval-behavior-and-timeout-are-compact-and-aligned');
  await page.setViewportSize({ width: 762, height: 550 });
  await page.getByRole('button', { name: '操作审批', exact: true }).click();
  const compactTimeoutRow = page.locator('.approval-timeout-row');
  await compactTimeoutRow.evaluate(row => row.scrollIntoView({ block: 'center' }));
  const compactApprovalGeometry = await compactTimeoutRow.evaluate(row => {
    const bounds = row.getBoundingClientRect();
    const actions = [...row.querySelectorAll('[role="radio"]')].map(node => node.getBoundingClientRect());
    return {
      viewport: { width: innerWidth, height: innerHeight },
      row: { x: bounds.x, y: bounds.y, width: bounds.width, height: bounds.height },
      actionRects: actions.map(box => ({ x: box.x, y: box.y, width: box.width, height: box.height })),
      fullyVisible: bounds.top >= 16 && bounds.bottom <= innerHeight - 16 && actions.every(box => box.top >= 16 && box.bottom <= innerHeight - 16),
      horizontalOverflow: document.documentElement.scrollWidth > innerWidth,
    };
  });
  assert.equal(compactApprovalGeometry.horizontalOverflow, false, JSON.stringify(compactApprovalGeometry));
  assert.equal(compactApprovalGeometry.fullyVisible, true, JSON.stringify(compactApprovalGeometry));
  assert.ok(compactApprovalGeometry.row.height < 150, JSON.stringify(compactApprovalGeometry));
  assert.ok(Math.max(...compactApprovalGeometry.actionRects.map(box => box.y)) - Math.min(...compactApprovalGeometry.actionRects.map(box => box.y)) < 4, JSON.stringify(compactApprovalGeometry));
  assert.ok(compactApprovalGeometry.actionRects.every(box => box.x >= 0 && box.x + box.width <= compactApprovalGeometry.viewport.width + 1), JSON.stringify(compactApprovalGeometry));
  await page.screenshot({ path: resolve(runtime.directory, 'approval-compact-762x550.png') });
  writeFileSync(resolve(runtime.directory, 'settings-layout-compact-geometry.json'), JSON.stringify(compactApprovalGeometry, null, 2));
  checks.push('approval-timeout-controls-remain-horizontal-at-762x550');
  await page.setViewportSize({ width: 980, height: 720 });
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
  await page.getByRole('button', { name: '工作流连接器', exact: true }).click();
  const connectorCard = page.locator('[data-setting="workflow-connectors"]');
  await connectorCard.locator('.workflow-connectors-empty').waitFor();
  assert.equal(await connectorCard.locator('.workflow-connectors-empty').getByText('尚未安装连接器', { exact: true }).count(), 1);
  assert.equal(await connectorCard.locator('.workflow-connectors-empty').getByRole('button', { name: '浏览工作流市场', exact: true }).isVisible(), true);
  await connectorCard.screenshot({ path: resolve(runtime.directory, 'workflow-connectors-empty.png') });
  await connectorCard.getByRole('button', { name: '浏览工作流市场', exact: true }).click();
  await page.getByRole('tab', { name: /工作流/ }).waitFor();
  checks.push('workflow-connector-empty-state-is-compact-and-opens-market');
  await page.getByRole('button', { name: '设置', exact: true }).click();
  await page.setViewportSize({ width: 762, height: 550 });
  await page.getByRole('button', { name: '远程任务', exact: true }).click();
  const remoteAccess = page.getByRole('combobox', { name: '远程任务访问范围', exact: true });
  const remoteAccessGeometry = await remoteAccess.evaluate(node => {
    const bounds = node.getBoundingClientRect();
    return { viewport: { width: innerWidth, height: innerHeight }, width: bounds.width, right: bounds.right, documentWidth: document.documentElement.scrollWidth, fullAccessLabel: [...node.options].find(option => option.value === 'full_access')?.textContent };
  });
  assert.ok(remoteAccessGeometry.width >= 280, JSON.stringify(remoteAccessGeometry));
  assert.equal(remoteAccessGeometry.documentWidth <= remoteAccessGeometry.viewport.width, true, JSON.stringify(remoteAccessGeometry));
  assert.equal(remoteAccessGeometry.fullAccessLabel, '允许访问本机全部文件（高风险）');
  const remoteAccessNotice = await page.locator('[data-setting="remote-access"]').innerText();
  assert.match(remoteAccessNotice, /允许当前账号访问本机全部文件/);
  await page.screenshot({ path: resolve(runtime.directory, 'remote-access-762x550.png') });
  for (const width of [680, 390, 320]) {
    await page.setViewportSize({ width, height: 520 });
    const narrowRemoteAccess = await remoteAccess.evaluate(node => {
      const bounds = node.getBoundingClientRect();
      const row = node.closest('[data-setting="remote-access"]');
      return { width: innerWidth, control: { left: bounds.left, right: bounds.right, width: bounds.width }, documentWidth: document.documentElement.scrollWidth,
        rowWidth: row.getBoundingClientRect().width, label: [...node.options].find(option => option.value === 'full_access')?.textContent };
    });
    assert.equal(narrowRemoteAccess.documentWidth <= width, true, JSON.stringify(narrowRemoteAccess));
    assert.ok(narrowRemoteAccess.control.left >= 0 && narrowRemoteAccess.control.right <= width + 1, JSON.stringify(narrowRemoteAccess));
    assert.ok(narrowRemoteAccess.control.width >= 200, JSON.stringify(narrowRemoteAccess));
    assert.equal(narrowRemoteAccess.label, '允许访问本机全部文件（高风险）');
    await page.screenshot({ path: resolve(runtime.directory, `remote-access-${width}.png`) });
  }
  const settingsScrollbar = await page.locator('.settings-rail').evaluate(node => ({
    width: getComputedStyle(node, '::-webkit-scrollbar').width,
    firefoxWidth: getComputedStyle(node).scrollbarWidth,
    buttonDisplay: getComputedStyle(node, '::-webkit-scrollbar-button').display,
  }));
  assert.equal(settingsScrollbar.width, '6px');
  assert.equal(settingsScrollbar.firefoxWidth, 'thin');
  assert.equal(settingsScrollbar.buttonDisplay, 'none');
  checks.push('high-risk-remote-file-scope-fits-762-680-390-and-320-css-px');
  checks.push('settings-rail-scrollbar-is-thin-and-has-no-arrow-buttons');
  assert.deepEqual(errors, []);
  await page.setViewportSize({ width: 980, height: 720 });
  await page.goto(`${page.url().split('?')[0]}?product-preview&page=settings&connector-read-error`);
  await page.getByRole('button', { name: '工作流连接器', exact: true }).click();
  await page.waitForFunction(() => window.desktopFixtureConnectorFailures === 0);
  const connectorReadError = page.locator('[data-setting="workflow-connectors"] [role="alert"]');
  await connectorReadError.waitFor();
  assert.equal(await page.locator('[data-setting="workflow-connectors"] .workflow-connectors-empty').count(), 0);
  await connectorReadError.getByRole('button', { name: '重新读取', exact: true }).click();
  await page.locator('[data-setting="workflow-connectors"] .workflow-connectors-empty').waitFor();
  checks.push('workflow-connector-read-error-does-not-masquerade-as-empty-and-recovers-on-retry');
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
