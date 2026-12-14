import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('git-workspaces', { shortTemporary: true });
const server = await createServer({
  root, configFile: false, cacheDir: runtime.cache, plugins: [react()],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const browser = await chromium.launch({ channel: 'msedge' });
const page = await browser.newPage({ viewport: { width: 1280, height: 820 }, reducedMotion: 'reduce' });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const checks = [];
const shot = name => page.screenshot({ path: resolve(runtime.directory, name + '.png') });

try {
  const origin = 'http://127.0.0.1:' + server.httpServer.address().port;
  await page.goto(origin + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&git-workspaces', { timeout: 120000, waitUntil: 'domcontentloaded' });
  const sidebar = page.locator('#shell-sidebar');
  const project = sidebar.getByRole('button', { name: '工作区 · 项目看板（2）', exact: true });
  await project.waitFor();
  assert.equal(await sidebar.getByRole('button', { name: '交付工具', exact: true }).count(), 1);
  assert.equal(await sidebar.getByRole('button', { name: /工作区 · 交付工具/ }).count(), 0);
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-git-status-reads')), null);
  checks.push('per-project count and no Git affordance for a non-Git project');

  await project.click();
  const drawer = page.getByRole('dialog', { name: /工作区.*项目看板/ });
  await drawer.getByRole('button', { name: /feature\/linked/ }).click();
  await drawer.getByText('trunk · 主工作区', { exact: true }).waitFor();
  await drawer.getByText('外部工作区', { exact: true }).waitFor();
  await drawer.getByText('有未提交改动', { exact: true }).waitFor();
  assert.equal(await drawer.evaluate(node => node.tagName), 'DIV');
  assert.notEqual(await drawer.getAttribute('aria-modal'), 'true');
  const detailGeometry = await drawer.boundingBox();
  assert.ok(detailGeometry && detailGeometry.width <= 400 && detailGeometry.height < 820);
  assert.equal(await page.locator('dialog:modal').count(), 0);
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-git-status-reads'))), ['C:/fixture/linked-workspace']);
  await shot('workspace-details-1280');
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '工作区 · 项目看板（2）');
  await project.click();
  await drawer.getByRole('button', {name:/主工作区/}).click();
  await drawer.getByRole('heading', {name:/主工作区/}).waitFor();
  await shot('main-workspace-details-1280');
  await page.locator('.workspace-conversation-compose textarea').click();
  await drawer.waitFor({state:'hidden'});
  checks.push('details are lazy and Escape returns focus');

  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  const header = page.locator('.conversation-reading-header');
  const current = header.getByRole('button', { name: '会话操作', exact: true });
  await current.waitFor();
  await page.setViewportSize({ width: 360, height: 720 });
  await page.evaluate(async () => {
    const appearance = await import('/src/appearance/store.ts');
    appearance.updateAppearance({ styleId: 'graphite', colorMode: 'dark', density: 'compact' });
  });
  await current.click();
  await page.getByRole('menuitem', { name: '工具与工作区', exact: true }).click();
  await page.getByRole('menuitem', { name: '当前工作区', exact: true }).click();
  await drawer.getByRole('heading', { name: '关联对话（2）', exact: true }).waitFor();
  await drawer.getByRole('button', { name: '发布前检查', exact: true }).waitFor();
  const bounds = await drawer.boundingBox();
  assert.ok(bounds && bounds.x >= 0 && bounds.x + bounds.width <= 360);
  assert.equal(await drawer.evaluate(node => node.scrollWidth > node.clientWidth), false);
  await shot('workspace-conversations-dark-360');
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '会话操作');
  checks.push('current-workspace details associate both conversations in a narrow dark window');

  await page.setViewportSize({ width: 1280, height: 820 });
  await page.goto(origin + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&git-workspaces&git-integration',
    { timeout: 120000, waitUntil: 'domcontentloaded' });
  await project.click();
  await drawer.getByRole('button', { name: /feature\/linked/ }).click();
  await drawer.getByRole('button', { name: '审阅合入差异', exact: true }).click();
  const range = drawer.getByRole('combobox', { name: '合入范围' });
  await range.selectOption('b'.repeat(40));
  await drawer.getByText('diff for first change', { exact: true }).waitFor();
  assert.equal(await drawer.getByRole('combobox', { name: '方式' }).isDisabled(), true);
  await drawer.getByRole('button', { name: '合入 → trunk', exact: true }).click();
  await drawer.getByText(/部分合入 · 截至/).waitFor();
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-git-integration-call'))),
    { source_head: 'a'.repeat(40), target_head: 'c'.repeat(40), method: 'squash', through_commit: 'b'.repeat(40) });
  await range.selectOption('');
  await drawer.getByText('diff includes follow-up', { exact: true }).waitFor();
  await drawer.getByRole('button', { name: '合入 → trunk', exact: true }).waitFor();
  checks.push('partial squash requires review of the chosen commit and leaves full integration available');

  await drawer.getByRole('button', { name: '创建草稿 PR', exact: true }).click();
  await drawer.getByRole('textbox', { name: 'PR 标题' }).fill('核对项目筛选');
  await drawer.getByRole('button', { name: '提交草稿 PR', exact: true }).click();
  await drawer.getByText('PR 待合入', { exact: true }).waitFor();
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-git-pr-call'))),
    { source_head: 'a'.repeat(40), target_head: 'd'.repeat(40), title: '核对项目筛选' });
  await drawer.getByRole('button', { name: '核对 PR 状态', exact: true }).click();
  await drawer.getByText('PR 已合入 · 主工作区待同步', { exact: true }).waitFor();
  await drawer.getByRole('button', { name: '同步主工作区', exact: true }).click();
  await drawer.getByText(/^全部合入/).waitFor();
  checks.push('PR intent uses the latest review, and remote merge stays separate from local sync');
  await page.goto(origin + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&git-workspaces&archive-completed',
    { timeout: 120000, waitUntil: 'domcontentloaded' });
  const conversationActions = page.getByRole('button', {name:'管理会话', exact:true});
  await conversationActions.click();
  await page.getByRole('menuitem', {name:'交付记录', exact:true}).click();
  let delivery = page.getByRole('dialog', {name:'交付记录', exact:true});
  await delivery.getByRole('textbox', {name:'交付摘要', exact:true}).fill('变更已检查，三个验证完成。');
  await delivery.getByRole('button', {name:'保存', exact:true}).click();
  await delivery.waitFor({state:'hidden'});
  await conversationActions.click();
  await page.getByRole('menuitem', {name:'交付记录', exact:true}).click();
  delivery = page.getByRole('dialog', {name:'交付记录', exact:true});
  await delivery.getByRole('textbox', {name:'交付摘要', exact:true}).waitFor();
  assert.equal(await delivery.getByRole('textbox', {name:'交付摘要', exact:true}).inputValue(), '变更已检查，三个验证完成。');
  await delivery.getByRole('button', {name:'取消', exact:true}).click();
  checks.push('a completed conversation can save and reopen its explicit delivery record');
  await page.getByRole('button', { name: '查看全部会话', exact: true }).first().click();
  const directory = page.getByRole('dialog', { name: /全部会话/ });
  await directory.getByRole('button', { name: '任务已完成', exact: true }).click();
  await directory.getByRole('button', { name: '核对本页可归档会话', exact: true }).click();
  await directory.getByText('本页可归档 1 个，保留 1 个。', { exact: true }).waitFor();
  await directory.getByRole('button', { name: '归档这些会话', exact: true }).click();
  await directory.getByText('已归档 1 个会话。', { exact: true }).waitFor();
  await directory.getByRole('button', { name: '已归档', exact: true }).click();
  await directory.getByRole('button', { name: /发布前检查/ }).waitFor();
  assert.equal(await directory.getByRole('button', { name: /优化项目筛选体验/ }).count(), 0);
  checks.push('archive is distinct from completion and a stored draft stays protected');
  await directory.getByRole('button', { name: '任务已完成', exact: true }).click();
  const autoArchive = directory.getByRole('combobox', { name: '自动归档' });
  assert.equal(await autoArchive.inputValue(), '0');
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-archive-after')), null);
  await autoArchive.selectOption('7');
  await page.waitForFunction(() => sessionStorage.getItem('fixture-archive-after') === '7');
  assert.equal(await page.evaluate(() => {
    const data = JSON.parse(localStorage.getItem('managed-conversation-browser-backend'));
    return Boolean(data.organization['managed:workspace-preview-followup'].archived);
  }), false);
  await autoArchive.selectOption('0');
  checks.push('automatic archive starts only after choosing a period and protects a persisted draft');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ checks, errors, viewport: bounds }, null, 2));
  console.log(JSON.stringify({ passed: true, groups: checks.length, evidence: runtime.directory }));
} catch (error) {
  await shot('failure').catch(() => {});
  throw error;
} finally {
  await browser.close();
  await server.close();
}
