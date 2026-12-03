import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('codex-workspace', { shortTemporary: true });
const inputs = ['src/components/Shell.tsx', 'src/components/GlobalNavigationRail.tsx','src/components/ContextMenuSurface.tsx', 'src/components/useNavigationPreference.ts', 'src/navigationPreferences.ts', 'src/pages/ConversationHeaderContext.tsx','src/pages/ConversationHistoryDirectory.tsx', 'src/components/ConversationShell.css', 'src/components/ConversationSidebarContext.tsx',
  'src/main.tsx', 'src/navigation.ts', 'src/pages/BuiltinAiProjectConversations.tsx', 'src/pages/WorkspaceConversationPanel.tsx',
  'src/pages/ConversationProjectList.tsx', 'scripts/fixtures/workspace-conversation.tsx', 'scripts/check-codex-workspace.browser.mjs'];
inputs.push(...["src/components/SecondarySidebarContext.tsx","src/components/SecondaryWorkspace.css","src/components/RetainedRegionPages.tsx","src/components/PluginApplicationIcon.ts","src/components/WorkflowSplitView.tsx","src/pages/PluginApplicationsPage.tsx","src/pluginApplicationPreferences.ts","src/navigation.ts","src/pages/WorkflowsPage.tsx","src/pages/SchedulesPage.tsx","src/pages/ScheduleAuthorizationPanel.tsx","src/work/viewContext.ts"].filter(path => !inputs.includes(path)));
inputs.push('src/components/useModalFocus.ts');
const hashes = () => Object.fromEntries(inputs.map(path => [path, createHash('sha256').update(readFileSync(resolve(root, path))).digest('hex')]));
const before = hashes(), checks = [], matrix = [], errors = [];
const server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react()], server: { host: '127.0.0.1', port: 0, hmr: false } });
await server.listen();
const browser = await chromium.launch({ headless: true, channel: 'msedge' });
const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, reducedMotion: 'reduce' });
const page = await context.newPage(); page.setDefaultTimeout(10000); page.on('pageerror', error => errors.push(error.message));
const base = `http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&sidebar-state`;
const sidebar = page.locator('#shell-sidebar'), message = page.getByRole('textbox', { name: '消息', exact: true });
const original = () => sidebar.locator('[data-session-row="managed:workspace-preview"]').first();
const followup = () => sidebar.locator('[data-session-row="managed:workspace-preview-followup"]').first();
const apply = value => page.evaluate(async value => (await import('/src/appearance/store.ts')).updateAppearance(value), value);
const geometry = () => page.evaluate(() => {
  const box = selector => { const node = document.querySelector(selector); if (!node || !node.getClientRects().length) return null;
    const r = node.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width, height: r.height, right: r.right, bottom: r.bottom }; };
  return { viewport: innerWidth, sidebar: box('#shell-sidebar'), chat: box('.builtin-ai-page-host.active .workspace-conversation'),
    composer: box('.builtin-ai-page-host.active .workspace-conversation-composer-card'), tools: box('.conversation-result-panel'),
    overflow: document.documentElement.scrollWidth > innerWidth };
});
try {
  await page.goto(base, { timeout: 120000, waitUntil: 'domcontentloaded' }); await original().waitFor(); await message.waitFor();
  assert.equal(await page.locator('.global-navigation-rail').count(), 1);
  assert.equal((await page.locator('.global-navigation-rail').boundingBox()).width, 52);
  assert.equal(await sidebar.locator('.conversation-utility-actions, .main-settings-entry, .sidebar-account').count(), 0);
  assert.equal(await page.locator('.section-navigation').count(), 0);
  assert.equal(await sidebar.locator('.workspace-conversations-list').count(), 1);
  assert.equal(await sidebar.getByRole('button', { name: '新对话', exact: true }).count(), 1);
  assert.equal(await sidebar.locator('.conversation-project-toggle[aria-expanded="true"]').count(), 1);
  checks.push('persistent-global-rail-with-independent-conversation-sidebar-without-business-tabs');
  const rows = sidebar.locator('.conversation-history-rows');
  assert.equal(await rows.evaluate(node => getComputedStyle(node).overflowX), 'hidden');
  await sidebar.getByRole('button', { name: '项目看板', exact: true }).focus();
  assert.equal(await rows.evaluate(node => node.scrollLeft), 0);
  checks.push('history-list-keeps-row-actions-without-horizontal-scrollbar');

  const draft = '对话主入口：切换辅助页面后保留这份草稿。'; await message.fill(draft);
  await page.getByRole('button', { name: '查看变更', exact: true }).click();
  await page.getByRole('tab', { name: '变更', exact: true }).waitFor();
  await page.getByRole('button', { name: '工作流', exact: true }).click();
  assert.equal(await sidebar.isVisible(), true); assert.equal(await sidebar.locator('.conversation-main-history').isVisible(), false); assert.equal(await message.isVisible(), false);
  await page.getByRole('button', { name: '对话', exact: true }).click(); assert.equal(await message.inputValue(), draft);
  assert.equal(await page.getByRole('tab', { name: '变更', exact: true }).isVisible(), true);
  checks.push('auxiliary-page-replaces-conversation-navigation-and-restores-draft-and-right-panel');

  await page.getByRole('button', { name: '收起右侧栏', exact: true }).click();
  await followup().click(); assert.equal(await message.inputValue(), ''); await message.fill('第二份独立草稿');
  await original().click(); assert.equal(await message.inputValue(), draft);
  await followup().click(); assert.equal(await message.inputValue(), '第二份独立草稿');
  await original().click();
  checks.push('session-switch-preserves-independent-drafts');

  for (const state of ['running', 'waiting', 'failed', 'unread']) {
    await page.evaluate(() => window.dispatchEvent(new Event('fixture-advance-sidebar-state')));
    await followup().locator(`.conversation-session-state.is-${state}`).waitFor();
  }
  await followup().click(); await followup().locator('.conversation-session-state.is-unread').waitFor({ state: 'hidden' });
  await original().click();
  checks.push('runtime-waiting-failure-unread-remain-conversation-state');

  await page.getByRole('button', { name: '更多入口', exact: true }).click();
  await page.getByRole('menuitem', { name: '最近工作', exact: true }).waitFor();
  for (const label of ['最近工作', '协作任务', '交付物', '微信', '项目', '市场', '开发工作区'])
    assert.equal(await page.getByRole('menuitem', { name: label, exact: true }).isVisible(), true, label);
  await page.keyboard.press('Escape');
  assert.equal(await page.getByRole('button', { name: '更多入口', exact: true }).evaluate(node => node === document.activeElement), true);
  checks.push('named-secondary-routes-and-menu-keyboard-return');
  await original().press('Shift+F10');
  const rowMenu = page.getByRole('menu', { name: '对话操作 · 发布前检查', exact: true });
  await rowMenu.waitFor();
  const menuBox = await rowMenu.boundingBox(); assert.ok(menuBox.x >= 0 && menuBox.y >= 0 && menuBox.x < 260);
  await rowMenu.getByRole('menuitem', { name: '会话详情', exact: true }).click();
  await page.getByRole('region', { name: '会话详情', exact: true }).waitFor();
  await page.getByRole('button', { name: '关闭会话详情', exact: true }).click();
  checks.push('sidebar-row-menu-opens-at-source-and-keeps-session-details-reachable');

  const splitter = page.getByRole('separator', { name: '调整主侧栏宽度', exact: true });
  const handle = await splitter.boundingBox(); assert.ok(handle.width >= 12);
  await page.mouse.move(handle.x + handle.width / 2, handle.y + 100); await page.mouse.down();
  await page.mouse.move(handle.x + handle.width / 2 + 40, handle.y + 100); await page.mouse.up();
  assert.equal(await splitter.getAttribute('aria-valuenow'), '300');
  await splitter.press('Enter');
  await splitter.focus(); await splitter.press('ArrowRight'); assert.equal(await splitter.getAttribute('aria-valuenow'), '272');
  await splitter.press('Enter'); assert.equal(await splitter.getAttribute('aria-valuenow'), '260');
  const project = sidebar.getByRole('button', { name: '项目看板', exact: true });
  await project.click(); assert.equal(await project.getAttribute('aria-expanded'), 'false');
  await page.reload(); await message.waitFor(); assert.equal(await project.getAttribute('aria-expanded'), 'false');
  await project.click(); await original().waitFor(); assert.equal(await message.inputValue(), draft);
  checks.push('sidebar-width-keyboard-reset-project-expansion-and-draft-survive-reload');

  for (const styleId of ['himind', 'graphite', 'paper']) for (const colorMode of ['light', 'dark']) for (const density of ['compact', 'comfortable']) {
    await apply({ styleId, colorMode, density }); const measured = await geometry();
    assert.equal(measured.overflow, false); assert.equal(measured.sidebar.width, 260); assert.ok(measured.chat.width >= 400);
    assert.equal(await message.inputValue(), draft);
    assert.equal(await sidebar.locator('.workspace-conversations-list').count(), 1);
    await page.screenshot({ path: resolve(runtime.directory, `${styleId}-${colorMode}-${density}.png`) });
    matrix.push({ styleId, colorMode, density, ...measured });
  }
  checks.push('three-styles-two-modes-two-densities-share-navigation-and-draft');

  await apply({ styleId: 'himind', colorMode: 'light', density: 'compact' });
  await page.getByRole('button', { name: '主导航', exact: true }).click(); assert.equal(await sidebar.isVisible(), false); assert.equal(await page.locator('.global-navigation-rail').isVisible(), true);
  await page.reload(); await message.waitFor(); assert.equal(await sidebar.isVisible(), false);
  await page.getByRole('button', { name: '主导航', exact: true }).click(); await original().waitFor();
  checks.push('desktop-collapse-persists-and-restores-conversation-sidebar-with-global-rail');

  for (const width of [1024, 768, 420, 360, 320]) {
    await page.setViewportSize({ width, height: 760 }); await message.waitFor();
    assert.equal((await geometry()).overflow, false);
    if (width < 900) {
      assert.equal(await sidebar.isVisible(), false);
      await page.getByRole('button', { name: '主导航', exact: true }).click();
      assert.equal(await sidebar.getAttribute('aria-modal'), 'true');
      assert.equal(await page.locator('main.main').getAttribute('inert'), '');
      await page.keyboard.press('Shift+Tab');
      assert.equal(await sidebar.evaluate(node => node.contains(document.activeElement)), true);
      await page.screenshot({ path: resolve(runtime.directory, `sidebar-${width}.png`) });
      await page.keyboard.press('Escape'); assert.equal(await sidebar.isVisible(), false);
      assert.equal(await page.getByRole('button', { name: '主导航', exact: true }).evaluate(node => node === document.activeElement), true);
      await page.getByRole('button', { name: '主导航', exact: true }).click(); await original().click();
      assert.equal(await sidebar.isVisible(), false); assert.equal(await message.inputValue(), draft);
    }
    matrix.push({ width, ...(await geometry()) });
    await page.screenshot({ path: resolve(runtime.directory, `conversation-${width}.png`) });
  }
  checks.push('responsive-1024-768-420-360-320-drawer-focus-inert-and-selection');

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.getByRole('button', { name: '新对话', exact: true }).click(); await message.waitFor();
  assert.equal(await message.inputValue(), ''); await message.fill('新对话的独立草稿');
  await original().click(); assert.equal(await message.inputValue(), draft);
  await page.keyboard.press('Control+n'); await message.waitFor(); assert.equal(await message.inputValue(), '新对话的独立草稿');
  assert.equal(await page.evaluate(() => Number(sessionStorage.getItem('fixture-create-count') || 0)), 0);
  checks.push('new-conversation-button-and-shortcut-stage-draft-without-creating-session');

  assert.deepEqual(errors, []); assert.deepEqual(hashes(), before, 'source must stay stable during validation');
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ kind: 'real-components-with-fixture-backend', checks, matrix, inputs: before, errors }, null, 2));
  console.log(`Codex workspace: ${checks.length} groups passed, ${matrix.length} layout combinations`);
} catch (error) {
  await page.screenshot({ path: resolve(runtime.directory, 'failure.png'), fullPage: true }).catch(() => {});
  writeFileSync(resolve(runtime.directory, 'failure.json'), JSON.stringify({ message: String(error), checks, matrix, errors }, null, 2)); throw error;
} finally { await browser.close(); await server.close(); }
