import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { executorTrigger, historyToggle, permissionMenu, permissionTrigger, selectExecutor, showHistory, showSessionDetails, waitForSessionFocus } from './fixtures/conversation-controls.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.CODEX_HOST_ALIGNMENT_EVIDENCE || resolve(root, '../.himind/long-tasks/himind-ui-alignment/evidence/codex-host-alignment');
mkdirSync(evidence, { recursive: true });
const server = await createServer({
  root,
  cacheDir: resolve(evidence, 'vite-cache'),
  configFile: false,
  plugins: [react(), {
    name: 'codex-host-alignment-fixture',
    configureServer(vite) {
      vite.middlewares.use('/__conversation', async (_request, response) => {
        response.setHeader('Content-Type', 'text/html');
        response.end(await vite.transformIndexHtml('/__conversation', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/workspace-conversation.tsx"></script></body></html>'));
      });
    },
  }],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const cases = [];
const errors = [];
const measure = page => page.evaluate(() => {
  const box = selector => {
    const element = document.querySelector(selector);
    if (!element) return null;
    const { left, right, top, bottom, width, height } = element.getBoundingClientRect();
    return { left, right, top, bottom, width, height };
  };
  return {
    width: innerWidth,
    height: innerHeight,
    history: box('.workspace-conversations-list'),
    conversation: box('.workspace-conversation'),
    workspace: box('.conversation-result-panel'),
    editor: box('.workspace-conversation-composer-card'),
    splitters: [...document.querySelectorAll('.shell-body > .panel-splitter, .workspace-conversation-stage-grid > .panel-splitter, .workspace-conversations-body > .panel-splitter')].map(element => element.getAttribute('aria-label')),
    overflow: document.documentElement.scrollWidth > innerWidth,
  };
});
async function checkHistoryActions() {
  const branchPage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  branchPage.on('pageerror', error => errors.push(error.message));
  await branchPage.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview&native-fork`);
  const branchLog = branchPage.getByRole('log', { name: '对话消息' });
  const branchReply = branchLog.locator('article.assistant').filter({ hasText: '构建检查已更新。' });
  await branchLog.getByText('只留在来源会话的后续回复', { exact: true }).waitFor();
  await branchReply.scrollIntoViewIfNeeded();
  await branchReply.hover();
  await branchReply.getByRole('button', { name: '更多回复操作', exact: true }).press('Enter');
  await branchPage.getByRole('menuitem', { name: '从这里分支', exact: true }).click();
  await branchPage.getByRole('heading', { name: '对话分支', exact: true }).waitFor();
  await branchReply.waitFor();
  assert.equal(await branchLog.getByText('只留在来源会话的后续回复', { exact: true }).count(), 0);
  await branchPage.screenshot({ path: resolve(evidence, 'native-fork-retained-history-1440.png') });
  await branchPage.getByRole('button', { name: '返回来源会话', exact: true }).click();
  await branchLog.getByText('只留在来源会话的后续回复', { exact: true }).waitFor();
  await branchPage.close();
  cases.push('native-fork-preserves-visible-history-through-the-selected-turn');

  for (const lostReply of [false, true]) {
    const revertPage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    revertPage.on('pageerror', error => errors.push(error.message));
    await revertPage.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview&native-fork&native-revert${lostReply ? '&revert-reply-lost' : ''}`);
    const revertLog = revertPage.getByRole('log', { name: '对话消息' });
    const user = revertLog.locator('article.user').filter({ hasText: '验证撤回边界' });
    const later = revertLog.getByText('只留在来源会话的后续回复', { exact: true });
    await later.waitFor();
    await revertPage.getByRole('textbox', { name: '消息' }).fill('回滚前保留的草稿');
    await user.hover();
    await user.getByRole('button', { name: '更多消息操作', exact: true }).press('Enter');
    await revertPage.getByRole('menuitem', { name: '回到这一轮前', exact: true }).click();
    const dialog = revertPage.getByRole('dialog', { name: '回到这一轮前', exact: true });
    await dialog.getByText('仅撤回本轮及之后的对话，文件保留。', { exact: false }).waitFor();
    await revertPage.screenshot({ path: resolve(evidence, 'native-revert-confirm-1440.png') });
    await dialog.getByRole('button', { name: '撤回消息', exact: true }).click();
    if (lostReply) {
      const check = revertPage.getByRole('button', { name: '刷新对话', exact: true });
      await check.waitFor();
      await revertPage.reload();
      await check.click();
      await check.waitFor({ state: 'hidden' });
    }
    await later.waitFor({ state: 'hidden' });
    await revertLog.getByText('构建检查已更新。', { exact: false }).waitFor();
    assert.equal(await revertPage.getByRole('textbox', { name: '消息' }).inputValue(), '回滚前保留的草稿');
    await revertPage.close();
    cases.push(lostReply ? 'native-revert-checks-the-original-request-after-reload' : 'native-revert-confirms-boundary-and-preserves-draft');
  }

  const editPage = await browser.newPage({ viewport: { width: 390, height: 820 } });
  editPage.on('pageerror', error => errors.push(error.message));
  await editPage.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview&native-fork&native-revert`);
  const editLog = editPage.getByRole('log', { name: '对话消息' });
  const editUser = editLog.locator('article.user').filter({ hasText: '验证撤回边界' });
  const input = editPage.getByRole('textbox', { name: '消息', exact: true });
  await editUser.getByRole('button', { name: '从这里编辑', exact: true }).click();
  const editDialog = editPage.getByRole('dialog', { name: '从这里编辑' });
  await editDialog.getByText('验证撤回边界', { exact: false }).waitFor();
  await editPage.screenshot({ path: resolve(evidence, 'edit-from-here-narrow.png') });
  await editDialog.getByRole('button', { name: '撤回并编辑' }).click();
  await editPage.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]')?.value.includes('验证撤回边界'));
  await input.fill('编辑后的问题');
  assert.equal(await input.inputValue(), '编辑后的问题');
  await editLog.getByText('只留在来源会话的后续回复', { exact: true }).waitFor({ state: 'hidden' });
  await editPage.close();
  cases.push('edit-from-here-loads-the-prompt-without-dispatching-it');

  const summaryPage = await browser.newPage({ viewport: { width: 390, height: 820 } });
  summaryPage.on('pageerror', error => errors.push(error.message));
  await summaryPage.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview&native-fork&summary-branch`);
  const summaryLog = summaryPage.getByRole('log', { name: '对话消息' });
  await summaryLog.getByText('只留在来源会话的后续回复', { exact: true }).waitFor();
  await summaryLog.locator('article.assistant').filter({ hasText: '构建检查已更新。' })
    .getByRole('button', { name: '更多回复操作', exact: true }).press('Enter');
  await summaryPage.getByRole('menuitem', { name: '带摘要新建对话', exact: true }).click();
  const summaryDialog = summaryPage.getByRole('dialog', { name: '从这里新建对话' });
  await summaryDialog.getByText('构建检查已更新。', { exact: false }).waitFor();
  assert.equal(await summaryDialog.getByText('只留在来源会话的后续回复', { exact: false }).count(), 0);
  await summaryPage.screenshot({ path: resolve(evidence, 'branch-with-summary-narrow.png') });
  await summaryDialog.getByRole('button', { name: '打开草稿', exact: true }).click();
  await summaryPage.waitForFunction(() => [...document.querySelectorAll('textarea')].some(input =>
    input.value.includes('前序对话摘要') && input.value.includes('构建检查已更新。')));
  await summaryPage.close();
  cases.push('summary-branch-respects-the-selected-reply-and-opens-an-unsent-draft');

}

try {
  if (process.argv.includes('--history-actions')) {
    await checkHistoryActions();
    assert.deepEqual(errors, []);
    writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', cases, errors }, null, 2));
    console.log(JSON.stringify({ passed: true, groups: cases.length, evidence }));
  } else {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview`);
  page.setDefaultTimeout(8000);
  await page.getByRole('log', { name: '对话消息' }).getByText('构建检查已更新。', { exact: false }).waitFor();
  await page.getByRole('button', { name: '查看变更', exact: true }).click();
  const panel = page.locator('.conversation-result-panel');
  await panel.waitFor();
  await panel.getByRole('tab', { name: '变更' }).waitFor();
  const initial = await measure(page);
  assert.equal(initial.overflow, false);
  assert.ok(initial.history.width >= 180 && initial.conversation.width >= 480 && initial.workspace.width >= 345, JSON.stringify(initial));
  assert.deepEqual(initial.splitters, ['调整主侧栏宽度', '调整结果审阅宽度']);
  await page.screenshot({ path: resolve(evidence, 'conversation-review-1440.png') });
  cases.push('turn-review-opens-beside-the-conversation');

  const rightSplitter = page.getByRole('separator', { name: '调整结果审阅宽度' });
  const beforeWidth = Number(await rightSplitter.getAttribute('aria-valuenow'));
  await rightSplitter.focus();
  await rightSplitter.press('ArrowLeft');
  assert.equal(Number(await rightSplitter.getAttribute('aria-valuenow')), beforeWidth + 12);
  await rightSplitter.press('Enter');
  const fileSplitter = panel.getByRole('separator', { name: '调整变更文件列表宽度' });
  const fileWidth = Number(await fileSplitter.getAttribute('aria-valuenow'));
  await fileSplitter.press('ArrowLeft');
  assert.equal(Number(await fileSplitter.getAttribute('aria-valuenow')), fileWidth + 12);
  await fileSplitter.press('Enter');
  await panel.getByRole('button', { name: '工作区变更', exact: true }).click();
  await panel.getByRole('region', { name: '已暂存', exact: true }).getByText('+true', { exact: true }).waitFor();
  await panel.getByRole('region', { name: '未暂存', exact: true }).getByText('+true, // 已核对', { exact: true }).waitFor();
  await page.screenshot({ path: resolve(evidence, 'conversation-workspace-git-1440.png') });
  const changeFilter = panel.getByRole('searchbox', { name: '筛选变更文件' });
  const previousChange = panel.getByRole('button', { name: '上一个变更文件' });
  const nextChange = panel.getByRole('button', { name: '下一个变更文件' });
  assert.ok(await previousChange.isDisabled());
  await nextChange.click();
  await panel.getByLabel('未跟踪文件内容').waitFor();
  assert.ok(await nextChange.isDisabled());
  await previousChange.click();
  await changeFilter.fill('missing-file');
  await panel.getByText('已加载的变更中没有匹配的文件。').waitFor();
  await changeFilter.fill('SRC draft');
  await panel.getByLabel('未跟踪文件内容').waitFor();
  await changeFilter.press('Escape');
  assert.equal(await changeFilter.inputValue(), '');
  await panel.getByRole('region', { name: '已暂存', exact: true }).waitFor();
  const gitFile = panel.getByRole('button', { name: 'src/draft.md', exact: true });
  if (await gitFile.isVisible()) await gitFile.click();
  else await panel.getByRole('combobox', { name: '工作区变更文件' }).selectOption('src/draft.md');
  await panel.getByLabel('未跟踪文件内容').getByText('工作区草稿', { exact: false }).waitFor();
  const turnChanges = panel.getByRole('button', { name: '轮次变更', exact: true });
  await turnChanges.click();
  assert.equal(await turnChanges.getAttribute('aria-pressed'), 'true');
  await panel.getByRole('region', { name: '已暂存', exact: true }).waitFor({ state: 'hidden' });
  for (const tool of ['文件', '浏览器', '终端']) {
    await page.getByRole('button', { name: '新建标签页' }).click();
    await page.getByRole('menuitem', { name: tool, exact: true }).click();
    await panel.getByRole('tab', { name: tool, exact: true }).waitFor();
  }
  await panel.getByRole('tab', { name: '文件', exact: true }).click();
  const directory = panel.getByRole('button', { name: 'config', exact: true });
  assert.equal(await directory.getAttribute('aria-expanded'), 'false');
  await directory.click();
  const releaseRow = panel.getByRole('button', { name: 'release.json', exact: true });
  await releaseRow.locator('.workspace-file-status').waitFor();
  assert.equal(await releaseRow.locator('.workspace-file-status').textContent(), 'MM');
  await releaseRow.press('Shift+F10');
  const fileMenu = page.getByRole('menu', { name: '文件操作 · config/release.json' });
  await fileMenu.getByRole('menuitem', { name: '查看文件变更' }).waitFor();
  await page.keyboard.press('Escape');
  assert.ok(await releaseRow.evaluate(node => document.activeElement === node));
  await releaseRow.click();
  const sourcePreview = panel.locator('pre.workspace-source[aria-label="文件内容"]');
  await sourcePreview.waitFor();
  assert.equal(await sourcePreview.textContent(), '{\n  "verifyArtifacts": true\n}');
  const gutter = sourcePreview.locator('.workspace-gutter');
  assert.equal(await gutter.getAttribute('data-numbers'), '1\n2\n3');
  assert.ok(await gutter.evaluate(node => node.clientWidth > 0 && getComputedStyle(node, '::before').content !== 'none'));
  assert.ok(await sourcePreview.evaluate(node => {
    const key = node.querySelector('.workspace-token-string');
    const value = node.querySelector('.workspace-token-literal');
    return key && value && getComputedStyle(key).color !== getComputedStyle(value).color;
  }));
  await panel.getByRole('button', { name: '在文件夹中定位', exact: true }).click();
  assert.deepEqual(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-workspace-reveal'))),
    { workspace: 'C:/fixture/dashboard-web', path: 'config/release.json' });
  await panel.getByRole('button', { name: '引用到草稿', exact: true }).click();
  await page.getByRole('group', { name: '引用的工作区文件' }).getByText('config/release.json', { exact: true }).waitFor();
  await page.screenshot({ path: resolve(evidence, 'conversation-workspace-file-1440.png') });
  await page.getByRole('button', { name: '移除文件引用 config/release.json', exact: true }).click();
  await panel.getByRole('tab', { name: '文件', exact: true }).click();
  assert.equal(await directory.getAttribute('aria-expanded'), 'true');
  await panel.getByRole('tab', { name: '浏览器', exact: true }).click();
  await panel.getByRole('textbox', { name: '网页地址' }).waitFor();
  await page.screenshot({ path: resolve(evidence, 'conversation-tools-tabs-1440.png') });
  cases.push('changes-files-browser-and-terminal-share-workspace-tabs-and-resizable-split-view');
  cases.push('workspace-file-tabs-use-directory-read-reveal-and-draft-reference-and-git-separates-sources');

  const rowPage = await browser.newPage({ viewport: { width: 1200, height: 850 } });
  rowPage.setDefaultTimeout(8000);
  rowPage.on('pageerror', error => errors.push(error.message));
  await rowPage.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview`);
  await rowPage.getByRole('log', { name: '对话消息' }).waitFor();
  const selectedRows = rowPage.locator('.conversation-session-item[data-selected="true"] .conversation-session-link');
  const selectedIds = () => selectedRows.evaluateAll(rows => [...new Set(rows.map(row => row.dataset.sessionRow))]);
  await selectedRows.first().waitFor();
  const current = rowPage.locator('.conversation-session-item[data-selected="true"]').first();
  assert.ok((await current.boundingBox()).height < 44, 'keep desktop rows compact');
  assert.match(await current.evaluate(node => getComputedStyle(node).boxShadow), /inset/);
  assert.equal(await selectedRows.first().getAttribute('aria-current'), 'page');
  assert.equal(await rowPage.locator('[data-selected="false"] > [data-session-row][aria-current]').count(), 0);
  const touch = await browser.newPage({ hasTouch: true, viewport: { width: 390, height: 844 } });
  touch.setDefaultTimeout(8000);
  await touch.goto(rowPage.url());
  await showHistory(touch);
  const touchRow = touch.locator('.conversation-session-item[data-selected="true"]:visible').first();
  await touchRow.waitFor();
  assert.ok(await touchRow.evaluate(node => node.scrollWidth <= node.clientWidth));
  for (const action of ['pin', 'more']) {
    const button = touchRow.locator(`.conversation-session-${action}`);
    const box = await button.boundingBox();
    assert.ok(box && box.width >= 44 && box.height >= 44, `${action} touch target`);
    await button.tap({ trial: true });
  }
  await touch.screenshot({ path: resolve(evidence, 'conversation-sidebar-touch.png') });
  await touchRow.locator('.conversation-session-more').tap();
  await touch.getByRole('menu', { name: /对话操作 ·/ }).waitFor();
  await touch.close();
  assert.deepEqual(await selectedIds(), ['managed:workspace-preview']);
  const recentRows = rowPage.locator('.workspace-conversations-list-section').filter({ has: rowPage.locator('summary', { hasText: /^最近$/ }) });
  const row = recentRows.locator('.conversation-session-item').filter({ has: rowPage.locator('.conversation-session-link', { hasText: '优化项目筛选体验' }) });
  await row.locator('.conversation-session-link').click({ button: 'right' });
  const rowMenu = rowPage.getByRole('menu', { name: /对话操作 ·/ });
  await rowMenu.waitFor();
  assert.deepEqual(await selectedIds(), ['managed:workspace-preview']);
  await rowPage.screenshot({ path: resolve(evidence, 'conversation-row-context-menu-1200.png') });
  await rowMenu.getByRole('menuitem', { name: '重命名', exact: true }).click();
  await rowPage.getByRole('textbox', { name: '会话标题', exact: true }).fill('项目筛选改进');
  await rowPage.getByRole('dialog', { name: '重命名对话' }).getByRole('button', { name: '保存', exact: true }).click();
  await recentRows.getByText('项目筛选改进', { exact: true }).waitFor();
  assert.deepEqual(await selectedIds(), ['managed:workspace-preview']);
  const firstRow = selectedRows.first();
  await firstRow.press('Shift+F10');
  await rowPage.getByRole('menuitem', { name: '置顶', exact: true }).waitFor();
  await rowPage.keyboard.press('Escape');
  await rowPage.waitForFunction(() => document.activeElement?.classList.contains('conversation-session-link'));
  await firstRow.press('F2');
  await rowPage.getByRole('textbox', { name: '会话标题', exact: true }).waitFor();
  await rowPage.keyboard.press('Escape');
  await showSessionDetails(rowPage);
  await rowPage.keyboard.press('Escape');
  await waitForSessionFocus(rowPage);
  cases.push('row-menu-right-click-shift-f10-and-f2-keep-the-current-session-selected');

  const historyPage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  historyPage.setDefaultTimeout(8000);
  historyPage.on('pageerror', error => errors.push(error.message));
  await historyPage.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview`);
  await historyPage.getByRole('log', { name: '对话消息' }).waitFor();
  await historyPage.evaluate(() => {
    const key = Object.keys(localStorage).find(value => value.startsWith('managed-conversation-browser-backend'));
    if (!key) throw new Error('Conversation fixture storage is missing');
    const backend = JSON.parse(localStorage.getItem(key));
    backend.organization ??= {};
    const sessions = [
      ['managed:history-pinned', '固定的常用对话', '1794979000', true],
      ['managed:history-recent-old', '较早更新的对话', '1795989000', false],
      ['managed:history-recent-new', '刚刚更新的对话', '1795990000', false],
    ];
    for (const [session_id, title, updated_at, pinned] of sessions) {
      backend.sessions.push({ session_id, runtime_provider: 'personal.codex', workspace_ref: 'C:/fixture/dashboard-web', project_id: 'fixture-project', provider_session_id: session_id });
      backend.organization[session_id] = { title, updated_at, pinned };
    }
    localStorage.setItem(key, JSON.stringify(backend));
  });
  await historyPage.reload();
  await historyPage.locator('.workspace-conversations-list-section').filter({ has: historyPage.locator('summary', { hasText: /^置顶$/ }) }).getByText('固定的常用对话', { exact: true }).waitFor();
  const historySections = historyPage.locator('.workspace-conversations-list-section');
  assert.deepEqual(await historySections.locator('summary').allTextContents(), ['置顶', '最近', '项目']);
  const historyProjects = historyPage.locator('.conversation-projects > details > summary');
  await historyProjects.press('Enter');
  await historySections.locator(':scope > .conversation-session-item .conversation-session-title').filter({ hasText: /^刚刚更新的对话$/ }).waitFor();
  assert.deepEqual(await historySections.locator(':scope > .conversation-session-item .conversation-session-title').evaluateAll(items => items.map(item => item.textContent)),
    ['部署回滚清单', '固定的常用对话', '刚刚更新的对话', '较早更新的对话', '发布前检查', '优化项目筛选体验', '整理安装包发布说明']);
  await historyPage.screenshot({ path: resolve(evidence, 'history-pinned-recent-1440.png') });
  await historyPage.locator('.workspace-conversations-list').screenshot({ path: resolve(evidence, 'history-pinned-recent-sidebar-1440.png') });
  const recent = historySections.filter({ has: historyPage.locator('summary', { hasText: /^最近$/ }) });
  await recent.locator('summary').click();
  assert.equal(await recent.getAttribute('open'), null);
  await historyPage.getByRole('searchbox', { name: '搜索对话' }).fill('较早更新');
  await historyPage.locator('.conversation-projects').waitFor({ state: 'detached' });
  await historyPage.getByText('较早更新的对话', { exact: true }).waitFor();
  assert.equal(await historyPage.getByText('刚刚更新的对话', { exact: true }).count(), 0);
  const matchingRow = historyPage.getByRole('button', { name: /^较早更新的对话/ });
  await matchingRow.press('Shift+F10');
  await historyPage.getByRole('menuitem', { name: '置顶', exact: true }).waitFor();
  await historyPage.keyboard.press('Escape');
  await historyPage.getByRole('searchbox', { name: '搜索对话' }).fill('');
  await recent.locator('summary').waitFor();
  assert.equal(await recent.getAttribute('open'), null);
  await recent.locator('summary').press('Enter');
  await matchingRow.waitFor();
  await matchingRow.press('Shift+F10');
  await historyPage.getByRole('menuitem', { name: '置顶', exact: true }).click();
  const pinned = historySections.filter({ has: historyPage.locator('summary', { hasText: /^置顶$/ }) });
  await pinned.getByRole('button', { name: /^较早更新的对话/ }).waitFor();
  await historyPage.waitForFunction(() => document.activeElement?.getAttribute('data-session-row') === 'managed:history-recent-old');
  assert.equal(await historyPage.locator('[data-session-row="managed:workspace-preview"][aria-pressed="true"]').count(), 1);
  cases.push('history-keeps-recency-and-fold-state-and-restores-focus-after-pinning');

  for (const [width, theme] of [[1440, 'dark'], [760, 'light'], [360, 'dark']]) {
    await historyPage.setViewportSize({ width, height: width < 800 ? 680 : 900 });
    await historyPage.emulateMedia({ colorScheme: theme });
    await showHistory(historyPage);
    const sidebar = historyPage.getByRole('complementary', { name: '对话列表' });
    await sidebar.locator('.workspace-conversations-list-section > summary').filter({ hasText: /^最近$/ }).waitFor();
    assert.ok(await sidebar.evaluate(element => element.scrollWidth <= element.clientWidth));
    const screenshot = { path: resolve(evidence, `history-sidebar-${theme}-${width}.png`), animations: 'disabled' };
    if (width === 360) await historyPage.screenshot(screenshot);
    else await sidebar.screenshot(screenshot);
  }

  const projectPage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  projectPage.setDefaultTimeout(8000);
  projectPage.on('pageerror', error => errors.push(error.message));
  const projectUrl = `http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview`;
  await projectPage.goto(projectUrl);
  const heading = projectPage.locator('.workspace-conversation-heading h2');
  const projects = projectPage.getByRole('group', { name: '项目列表' });
  const project = name => projects.getByRole('button', { name, exact: true });
  const projectGroup = name => projects.locator('.conversation-project-group').filter({ has: projectPage.getByRole('button', { name, exact: true }) });
  const rowInProject = (name, id) => projectGroup(name).locator(`[data-session-row="${id}"]`);
  await heading.filter({ hasText: /^发布前检查$/ }).waitFor();
  assert.equal(await project('项目看板').getAttribute('aria-expanded'), 'true');
  assert.equal(await project('设计资料').getAttribute('aria-expanded'), 'true');
  await projectGroup('设计资料').getByText('暂无会话', { exact: true }).waitFor();
  await rowInProject('项目看板', 'managed:workspace-preview').waitFor();
  assert.equal(await heading.innerText(), '发布前检查');
  assert.equal(await project('项目看板').getAttribute('aria-current'), 'location');
  assert.equal(await projectPage.locator('[data-session-row="managed:workspace-preview"]').count(), 1, 'recent history does not repeat rows visible inside a project');
  await rowInProject('项目看板', 'managed:workspace-preview').click();
  assert.equal(await projectPage.locator('[data-session-row="managed:workspace-preview"][aria-pressed="true"]').count(), 1);
  await projectPage.screenshot({ path: resolve(evidence, 'project-conversation-sidebar-1440.png') });
  await projectPage.getByRole('complementary', { name: '对话列表' }).screenshot({ path: resolve(evidence, 'project-sidebar-detail.png') });
  assert.equal(await project('交付工具').getAttribute('aria-expanded'), 'true');
  await rowInProject('交付工具', 'managed:preview-release-notes').click();
  await heading.filter({ hasText: /^整理安装包发布说明$/ }).waitFor();
  await projectPage.getByRole('log', { name: '对话消息' }).getByText('已整理「整理安装包发布说明」的检查记录。').waitFor();
  assert.equal(await project('交付工具').getAttribute('aria-current'), 'location');
  assert.equal(await project('设计资料').getAttribute('aria-expanded'), 'true');
  await rowInProject('项目看板', 'managed:workspace-preview').click();
  await heading.filter({ hasText: /^发布前检查$/ }).waitFor();
  await project('项目看板').click();
  assert.equal(await projectPage.locator('[data-session-row="managed:workspace-preview"][aria-pressed="true"]').count(), 1);
  cases.push('sidebar-expands-projects-in-place-and-opens-exact-cross-project-conversations');

  const projectDraft = projectPage.getByRole('textbox', { name: '消息', exact: true });
  const newIn = name => projects.getByRole('button', { name: `新建对话 · ${name}`, exact: true });
  await newIn('集成测试').click();
  await projectDraft.fill('集成项目独立草稿');
  await newIn('设计资料').click();
  assert.equal(await projectDraft.inputValue(), '');
  await projectDraft.fill('另一个项目的草稿');
  await newIn('集成测试').click();
  assert.equal(await projectDraft.inputValue(), '集成项目独立草稿');
  assert.equal(await projectPage.getByRole('combobox', { name: '对话目录', exact: true }).inputValue(), 'C:/fixture/preview-integrations');
  assert.equal(await projectPage.evaluate(() => sessionStorage.getItem('fixture-last-create-input')), null);
  await projectDraft.press('Enter');
  await projectPage.waitForFunction(() => Boolean(sessionStorage.getItem('fixture-last-create-input')));
  const created = await projectPage.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
  assert.equal(created.project_id, 'preview-integrations');
  assert.equal(created.workspace_root, 'C:/fixture/preview-integrations');
  cases.push('project-new-chat-restores-its-draft-and-creates-in-the-selected-project');

  const oldPage = await browser.newPage({ viewport: { width: 360, height: 720 } });
  oldPage.setDefaultTimeout(8000);
  oldPage.on('pageerror', error => errors.push(error.message));
  await oldPage.addInitScript(() => {
    if (!localStorage.getItem('himind.conversation.last-project.v1')) localStorage.setItem('himind.conversation.last-project.v1', 'fixture-project');
  });
  await oldPage.goto(projectUrl + '&target=home&project-history-stress');
  const oldSidebar = oldPage.getByRole('complementary', { name: '对话列表' });
  await oldSidebar.getByRole('searchbox', { name: '搜索对话', exact: true }).waitFor();
  assert.equal(await oldPage.getByRole('log', { name: '对话消息' }).isVisible(), false, 'a fresh narrow window starts in history');
  assert.equal(await oldSidebar.getByRole('button', { name: '交付工具', exact: true }).getAttribute('aria-expanded'), 'true');
  const releasedChats = oldSidebar.locator('.conversation-project-group').filter({ has: oldPage.getByRole('button', { name: '交付工具', exact: true }) });
  const moreReleased = releasedChats.getByRole('button', { name: '查看更多', exact: true });
  await moreReleased.click();
  await releasedChats.getByText('交付构建记录 94', { exact: true }).waitFor();
  assert.equal(await releasedChats.locator('[data-session-row]').count(), 16);
  const searchAll = oldSidebar.getByRole('searchbox', { name: '搜索对话' });
  const searchTop = (await searchAll.boundingBox()).y;
  const historyRows = oldSidebar.locator('.conversation-history-rows');
  await historyRows.evaluate(element => { element.scrollTop = element.scrollHeight; });
  assert.ok(await historyRows.evaluate(element => element.scrollTop > 0));
  assert.equal((await searchAll.boundingBox()).y, searchTop, 'scrolling history keeps its search in place');
  await searchAll.fill('整理安装包发布说明');
  await oldSidebar.locator('.conversation-projects').waitFor({ state: 'detached' });
  const oldThread = oldSidebar.getByRole('button', { name: /^整理安装包发布说明/ });
  await oldThread.waitFor();
  assert.equal(await oldSidebar.getByRole('group', { name: '项目列表' }).count(), 0);
  assert.ok(await oldSidebar.evaluate(element => element.scrollWidth <= element.clientWidth));
  await oldThread.click();
  await oldPage.locator('.workspace-conversation-heading h2').filter({ hasText: /^整理安装包发布说明$/ }).waitFor();
  await oldPage.getByRole('log', { name: '对话消息' }).getByText('已整理「整理安装包发布说明」的检查记录。').waitFor();
  assert.equal(await oldSidebar.isVisible(), false);
  await oldPage.reload();
  await oldSidebar.getByRole('searchbox', { name: '搜索对话', exact: true }).waitFor();
  await oldPage.getByRole('button', { name: '返回对话', exact: true }).click();
  await oldPage.getByRole('log', { name: '对话消息' }).getByText('已整理「整理安装包发布说明」的检查记录。').waitFor();
  assert.equal(await oldPage.locator('.workspace-conversation-heading h2').innerText(), '整理安装包发布说明');
  cases.push('project-pagination-and-global-search-find-old-sessions-on-narrow-screens');

  await page.getByRole('button', { name: '新建对话', exact: true }).click();
  const draft = page.getByRole('textbox', { name: '消息', exact: true });
  await draft.fill('执行器菜单应保留这份草稿');
  const executor = executorTrigger(page);
  await executor.click();
  const executorOptions = page.locator('.conversation-toolbar-menu.is-executor[open] [data-executor]');
  assert.equal(await executorOptions.count(), 4);
  const logoResults = await executorOptions.evaluateAll(options => options.map(option => {
    const image = option.querySelector('img');
    return { name: option.innerText.trim(), src: image?.getAttribute('src'), loaded: Boolean(image?.complete && image.naturalWidth > 0) };
  }));
  assert(logoResults.every(result => result.loaded), JSON.stringify(logoResults));
  await page.screenshot({ path: resolve(evidence, 'executor-brand-menu-1440.png') });
  await page.keyboard.press('Escape');
  for (const [provider, name] of [['personal.codex', 'Codex'], ['personal.claude', 'Claude Code'], ['acp.opencode', 'OpenCode'], ['acp.deepseek-harness', 'DeepSeek Harness']]) {
    await selectExecutor(page, provider);
    assert.equal(await executor.getAttribute('aria-description'), name);
  }
  assert.equal(await draft.inputValue(), '执行器菜单应保留这份草稿');
  const permission = permissionTrigger(page);
  await permission.click();
  await page.locator('.conversation-toolbar-menu.is-permission [data-permission="read_only"]').waitFor();
  await page.screenshot({ path: resolve(evidence, 'permission-menu-1440.png') });
  await page.locator('[data-permission="full_access"]').click();
  assert.match(await permission.getAttribute('aria-description'), /完全访问/);
  assert.equal(await draft.inputValue(), '执行器菜单应保留这份草稿');
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-create-count')), null);
  await page.screenshot({ path: resolve(evidence, 'composer-executor-model-permission-1440.png') });
  await permission.press('Enter');
  await permission.press('Escape');
  assert.equal(await permission.evaluate(element => element === document.activeElement), true);
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await page.waitForFunction(() => sessionStorage.getItem('fixture-last-create-input'));
  const sent = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-last-create-input')));
  assert.equal(sent.execution_access, 'full_access');
  assert.equal(sent.runtime_provider, 'acp.deepseek-harness');
  await permission.click();
  await permissionMenu(page).getByText('权限在创建对话时绑定').waitFor();
  assert.equal(await permissionMenu(page).locator('[data-permission]').count(), 0);
  await page.keyboard.press('Escape');
  cases.push('executor-logo-model-permission-selection-keeps-the-draft-and-returns-focus');

  await rowPage.setViewportSize({ width: 760, height: 520 });
  if (!await rowPage.locator('.conversation-result-panel').count()) await rowPage.getByRole('button', { name: '查看变更', exact: true }).click();
  const compactPanel = rowPage.locator('.conversation-result-panel');
  await compactPanel.waitFor();
  await rowPage.screenshot({ path: resolve(evidence, 'compact-review-drawer-760x520.png') });
  await compactPanel.getByRole('button', { name: '收起右侧栏' }).click();
  await showHistory(rowPage);
  await firstRow.press('Shift+F10');
  await rowPage.getByRole('menuitem', { name: '会话详情', exact: true }).click();
  await rowPage.getByRole('dialog', { name: '会话详情', exact: true }).waitFor();
  await rowPage.keyboard.press('Escape');
  await historyToggle(rowPage).evaluate(element => element.focus());
  await showHistory(rowPage);
  await rowPage.emulateMedia({ colorScheme: 'dark' });
  const compact = await measure(rowPage);
  assert.equal(compact.overflow, false);
  await rowPage.screenshot({ path: resolve(evidence, 'conversation-compact-760x520.png') });
  cases.push('compact-viewport-keeps-history-workspace-and-composer-within-the-window');

  for (const lostReply of [false, true]) {
    const sidePage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    sidePage.on('pageerror', error => errors.push(error.message));
    await sidePage.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview&side-chat${lostReply ? '&side-reply-lost' : ''}`);
    const transcript = sidePage.getByRole('log', { name: '对话消息' });
    const sourceMessage = transcript.getByText('构建检查已更新。', { exact: false });
    const sideMessage = transcript.getByText('侧会话独立回复', { exact: true });
    const composer = sidePage.getByRole('textbox', { name: '消息', exact: true });
    await sourceMessage.waitFor();
    await composer.fill('来源草稿');
    await sidePage.getByRole('button', { name: '会话操作', exact: true }).click();
    await sidePage.getByRole('menuitem', { name: '新建侧会话', exact: true }).click();
    if (lostReply) {
      assert.equal(await sidePage.getByText(/侧会话创建结果待核对/).count(), 0);
      await sidePage.reload();
      await sideMessage.waitFor({ timeout: 6000 });
      assert.equal(await sidePage.evaluate(() => sessionStorage.getItem('fixture-side-creates')), '1');
    }
    await sideMessage.waitFor();
    assert.equal(await sourceMessage.count(), 0);
    assert.equal(await composer.inputValue(), '');
    await sidePage.reload();
    await sideMessage.waitFor();
    await sidePage.getByRole('button', { name: '返回来源会话', exact: true }).click();
    await sourceMessage.waitFor();
    assert.equal(await composer.inputValue(), '来源草稿');
    assert.equal(await sideMessage.count(), 0);
    await sidePage.setViewportSize({ width: 360, height: 680 });
    await sidePage.getByRole('button', { name: '会话操作', exact: true }).click();
    await sidePage.getByRole('menuitem', { name: '侧会话', exact: true }).click();
    const chooseSide = sidePage.getByRole('menuitem', { name: '侧会话', exact: true });
    const box = await chooseSide.boundingBox();
    assert.ok(box && box.x >= 0 && box.x + box.width <= 360, JSON.stringify(box));
    await sidePage.screenshot({ path: resolve(evidence, 'side-chat-list-360.png') });
    await chooseSide.click();
    await sideMessage.waitFor();
    await sideMessage.hover();
    await sideMessage.locator('xpath=ancestor::article').getByRole('button', { name: '更多回复操作', exact: true }).press('Enter');
    await sidePage.getByRole('menuitem', { name: '带回来源草稿', exact: true }).click();
    await sourceMessage.waitFor();
    await sidePage.waitForFunction(() => document.querySelector('textarea[aria-label="消息"]')?.value.includes('侧会话独立回复'));
    assert.equal(await composer.inputValue(), '来源草稿\n\n侧会话结果\n> 侧会话独立回复');
    assert.equal(await transcript.getByText('侧会话独立回复', { exact: true }).count(), 0);
    assert.equal(await sidePage.evaluate(() => Object.keys(JSON.parse(localStorage.getItem('managed-conversation-browser-backend')).sideChats).length), 1);
    assert.equal((await measure(sidePage)).overflow, false);
    await sidePage.screenshot({ path: resolve(evidence, 'side-chat-return-draft-360.png') });
    await sidePage.close();
    cases.push(lostReply ? 'side-chat-lost-receipt-reconciles-after-reload-without-creating-another-thread' : 'side-chat-narrow-parent-navigation-and-explicit-draft-return');
  }

  await checkHistoryActions();

  const sidebarPage = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  sidebarPage.on('pageerror', error => errors.push(error.message));
  await sidebarPage.goto(`http://127.0.0.1:${server.httpServer.address().port}/__conversation?shell-entry&workspace-preview&sidebar-state`);
  const sessionRow = sidebarPage.locator('[data-session-row="managed:workspace-preview-followup"]').first();
  await sessionRow.waitFor();
  assert.equal(await sessionRow.locator('.conversation-session-state').count(), 0);
  for (const state of ['running', 'waiting', 'failed', 'unread']) {
    await sidebarPage.evaluate(() => window.dispatchEvent(new Event('fixture-advance-sidebar-state')));
    await sessionRow.locator(`.conversation-session-state.is-${state}`).waitFor();
  }
  await sidebarPage.screenshot({ path: resolve(evidence, 'conversation-sidebar-unread-1440.png') });
  await sessionRow.click();
  await sessionRow.locator('.conversation-session-state.is-unread').waitFor({ state: 'hidden' });
  await sidebarPage.close();
  cases.push('sidebar-reuses-runtime-states-and-clears-unread-after-reading');

  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', referenceCommit: '3359eb3851debd36d336c344392ef92aa284c246', cases, initial, compact, logos: logoResults, errors }, null, 2));
  console.log(`Codex Host alignment browser fixture: ${cases.length} scenarios passed`);
  }
} catch (error) {
  for (const context of browser.contexts()) for (const page of context.pages()) {
    await page.screenshot({ path: resolve(evidence, 'failure.png'), fullPage: true, timeout: 2000 }).catch(() => {});
  }
  throw error;
} finally {
  await browser.close();
  await server.close();
}
