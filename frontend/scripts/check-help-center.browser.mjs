import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.HELP_CENTER_EVIDENCE || resolve(root, '../target/help-center-browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false, plugins: [react(), {
  name: 'help-center-fixture', configureServer(vite) { vite.middlewares.use('/__help', async (_request, response) => {
    response.setHeader('Content-Type', 'text/html');
    response.end(await vite.transformIndexHtml('/__help', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/help-center.tsx"></script></body></html>'));
  }); },
}], server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const errors = [], checks = [], measurements = [];
const url = `http://127.0.0.1:${server.httpServer.address().port}/__help`;
async function open(mode = '', width = 1200) {
  const page = await browser.newPage({ viewport: { width, height: 850 } });
  page.on('pageerror', e => errors.push(e.message));
  await page.goto(`${url}?mode=${mode}`);
  return page;
}
async function ready(page) {
  await page.locator('.help-list>button').first().waitFor({ state: 'attached' });
  const heading = page.getByRole('heading', { name: '检查项目状态', exact: true });
  if (page.viewportSize().width <= 760 && !await heading.isVisible()) await page.locator('.help-list>button').first().click();
  await heading.waitFor();
}
async function params(page) { await page.getByLabel('日期（必填）').fill('2026-11-24'); await page.getByLabel('范围（必填）').selectOption('当前项目'); }
async function generate(page) { await params(page); await page.getByRole('button', { name: '用此模板', exact: true }).click(); await page.getByRole('region', { name: '提示词预览' }).waitFor(); }
try {
  for (const [mode, text, retry] of [
    ['search-error', '帮助目录读取失败，请重试。', '重新读取'],
    ['detail-error', '指南读取失败，可能已更新或移除。', '重新读取指南'],
  ]) {
    const page = await open(mode); await page.getByText(text, { exact: false }).waitFor();
    await page.getByRole('button', { name: retry, exact: true }).click(); await ready(page);
    checks.push(mode + ' recovers'); await page.close();
  }
  const loading = await open('loading'); await loading.getByText('正在读取帮助…').waitFor(); await ready(loading); await loading.close(); checks.push('loading');
  const source = await open('source-empty'); await source.getByText('此来源没有匹配的指南。').waitFor(); await source.getByRole('button', { name: '查看全部来源' }).click(); await ready(source); await source.close(); checks.push('source empty recovers');
  const issueRecovery = await open('source-issue');
  await issueRecovery.getByText('部分指南未加载（25）', { exact: true }).waitFor();
  await issueRecovery.getByText('部分指南未加载（25）', { exact: true }).click();
  const sourceIssues = issueRecovery.locator('.help-source-issue');
  assert.equal(await sourceIssues.count(), 25);
  assert.equal(await sourceIssues.getByRole('button', { name: '重新读取来源', exact: true }).count(), 25);
  const sourceNames = await sourceIssues.locator('strong').allTextContents();
  assert.equal(new Set(sourceNames).size, 25);
  const sourceIssue = sourceIssues.filter({ hasText: '损坏指南' });
  await issueRecovery.setViewportSize({ width: 390, height: 850 });
  assert.equal(await issueRecovery.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  const sourceRowBounds = await sourceIssues.evaluateAll(rows => rows.map(row => {
    const rect = row.getBoundingClientRect();
    return { left: rect.left, right: rect.right };
  }));
  assert.equal(sourceRowBounds.every(rect => rect.left >= 0 && rect.right <= 390 + 1), true);
  const issueLayout = await issueRecovery.evaluate(() => {
    const box = selector => {
      const rect = document.querySelector(selector).getBoundingClientRect();
      return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom };
    };
    return {
      header: box('.help-center .page-header'),
      headerStyle: {
        display: getComputedStyle(document.querySelector('.help-center .page-header')).display,
        columns: getComputedStyle(document.querySelector('.help-center .page-header')).gridTemplateColumns,
        rows: getComputedStyle(document.querySelector('.help-center .page-header')).gridTemplateRows,
      },
      actions: box('.help-center .page-actions'),
      actionsPosition: getComputedStyle(document.querySelector('.help-center .page-actions')).position,
      search: box('.help-search'),
      issues: box('.help-issues'),
      issueSummary: box('.help-issues > summary'),
      firstSource: box('.help-source-issue'),
    };
  });
  console.log('Help source issue geometry:', JSON.stringify(issueLayout));
  assert.ok(issueLayout.header.bottom <= issueLayout.issues.top + 1, JSON.stringify(issueLayout));
  assert.ok(issueLayout.search.bottom <= issueLayout.issues.top + 1, JSON.stringify(issueLayout));
  assert.ok(issueLayout.issueSummary.bottom <= issueLayout.firstSource.top + 1, JSON.stringify(issueLayout));
  await issueRecovery.screenshot({ path: resolve(evidence, 'help-25-source-issues-390.png') });
  await sourceIssue.getByText('损坏指南', { exact: true }).waitFor();
  await sourceIssue.getByRole('button', { name: '重新读取来源', exact: true }).click();
  await sourceIssue.getByText('查看原因', { exact: true }).click();
  await sourceIssue.getByText('目录无效', { exact: true }).waitFor();
  await sourceIssue.getByRole('button', { name: '重新读取来源', exact: true }).click();
  await issueRecovery.locator('.help-list').getByRole('button', { name: /恢复读取的指南/ }).waitFor();
  assert.equal(await sourceIssues.count(), 24);
  assert.equal(await issueRecovery.getByText('部分指南未加载（24）', { exact: true }).count(), 1);
  checks.push('all-25-help-source-failures-are-identifiable-and-retryable-at-390px;one-recovered-source-clears-without-hiding-the-rest');
  await issueRecovery.close();
  const page = await open(); await ready(page);
  assert.equal(await page.locator('.help-markdown img,.help-markdown script').count(), 0);
  await page.getByRole('textbox', { name: '搜索任务或手册' }).fill('不存在');
  await page.getByText('没有匹配的任务或手册。').waitFor(); await page.getByRole('button', { name: '清除搜索' }).click(); await ready(page);
  await page.getByRole('button', { name: '使用手册', exact: true }).click(); await page.getByRole('heading', { name: '开始使用' }).waitFor();
  assert.equal(await page.getByRole('button', { name: '用此模板' }).count(), 0);
  await page.getByRole('button', { name: '能做什么', exact: true }).click(); await ready(page); await generate(page);
  assert.equal(await page.getByRole('textbox', { name: '生成的提示词' }).inputValue(), '检查 2026-11-24 的 当前项目');
  await page.getByRole('button', { name: '复制提示词' }).click(); await page.getByText(/提示词已复制|复制失败/).waitFor();
  await page.getByLabel('项目', { exact: true }).selectOption('help-project'); await page.getByLabel('目标对话', { exact: true }).selectOption('help-target');
  await page.getByRole('button', { name: '放入目标草稿' }).click(); await page.getByText('已打开目标：help-project').waitFor();
  assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:help-project')).drafts['help-target']), '检查 2026-11-24 的 当前项目');
  assert.equal(await page.evaluate(() => window.helpFixture.calls.filter(c => /send/i.test(c.name)).length), 0);
  assert.equal(await page.evaluate(() => window.helpFixture.calls.filter(c => c.name === 'render').every(c => !('optionalDate' in c.input.args))), true);
  await page.close(); checks.push('search/manual/preview/copy/stage without send');
  for (const [mode, message] of [['draft', '目标已有草稿'], ['busy', '目标对话仍在运行']]) {
    const target = await open(mode); await ready(target); await generate(target);
    await target.getByLabel('项目', { exact: true }).selectOption('help-project'); await target.getByLabel('目标对话', { exact: true }).selectOption('help-target');
    await target.getByRole('button', { name: '放入目标草稿' }).click(); await target.getByText(message, { exact: false }).waitFor();
    if (mode === 'draft') assert.equal(await target.evaluate(() => JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:help-project')).drafts['help-target']), '保留原草稿');
    checks.push(mode + ' protected'); await target.close();
  }
  for (const [mode, message] of [['no-project', '还没有项目。请先在工作区登记项目。'], ['no-session', '此项目没有可接收的对话。请先在 AI 对话中新建。']]) {
    const target = await open(mode); await ready(target); await generate(target);
    if (mode === 'no-session') await target.getByLabel('项目', { exact: true }).selectOption('help-project');
    await target.getByText(message).waitFor(); assert.equal(await target.getByRole('button', { name: '放入目标草稿' }).isEnabled(), false);
    checks.push(mode); await target.close();
  }
  const extensionTask = await open('extension-task'); await ready(extensionTask); await generate(extensionTask);
  await extensionTask.getByText(/开发来源 · 条件待检查/).waitFor();
  assert.equal(await extensionTask.locator('option[value="ordinary-project"]').count(), 0,
    'extension help draft must not offer an unrelated project');
  await extensionTask.getByLabel('项目', { exact: true }).selectOption('help-project');
  await extensionTask.getByLabel('目标对话', { exact: true }).selectOption('help-target');
  await extensionTask.getByRole('button', { name: '放入目标草稿' }).click();
  await extensionTask.getByText('已打开目标：help-project').waitFor();
  assert.equal(await extensionTask.evaluate(() => JSON.parse(localStorage.getItem('workspace-conversation-ui.v1:help-project')).drafts['help-target']), '检查 2026-11-24 的 当前项目');
  await extensionTask.close(); checks.push('extension help stages only into an exact extension-workspace project');
  const noExtensionWorkspace = await open('extension-workspace-invalid'); await ready(noExtensionWorkspace); await generate(noExtensionWorkspace);
  await noExtensionWorkspace.getByText(/没有可用的扩展开发工作区/).waitFor();
  assert.equal(await noExtensionWorkspace.getByRole('button', { name: '放入目标草稿' }).isEnabled(), false);
  await noExtensionWorkspace.close(); checks.push('extension help blocks staging when extension workspace is unavailable');
  const extensionWorkspaceDrift = await open('extension-workspace-drift'); await ready(extensionWorkspaceDrift); await generate(extensionWorkspaceDrift);
  await extensionWorkspaceDrift.getByLabel('项目', { exact: true }).selectOption('help-project');
  await extensionWorkspaceDrift.getByLabel('目标对话', { exact: true }).selectOption('help-target');
  await extensionWorkspaceDrift.getByRole('button', { name: '放入目标草稿' }).click();
  const driftAlert = extensionWorkspaceDrift.getByRole('alert');
  await driftAlert.waitFor();
  assert.match(await driftAlert.innerText(), /目标项目已移出当前工作区|目标对话的实际工作区与扩展开发工作区不一致/);
  assert.equal(await extensionWorkspaceDrift.evaluate(() => localStorage.getItem('workspace-conversation-ui.v1:help-project')), null);
  await extensionWorkspaceDrift.close(); checks.push('extension workspace drift rejects staging without writing a draft');
  const stale = await open(); await ready(stale); await params(stale);
  await stale.evaluate(() => window.helpFixture.delayNextRender()); await stale.getByRole('button', { name: '用此模板' }).click();
  await stale.getByLabel('范围（必填）').selectOption('全部项目'); await stale.evaluate(() => window.helpFixture.releaseRender());
  await stale.waitForTimeout(100); assert.equal(await stale.getByRole('region', { name: '提示词预览' }).count(), 0); await stale.close(); checks.push('stale enum render rejected');
  const more = await open('pagination'); await ready(more); await more.getByRole('button', { name: '更多指南' }).click();
  await more.getByRole('textbox', { name: '搜索任务或手册' }).fill('不可用'); await more.getByRole('heading', { name: '处理不可用插件', exact: true }).waitFor();
  await more.evaluate(() => window.helpFixture.releaseMore()); await more.waitForTimeout(100); assert.equal(await more.getByText('不应混入搜索的后续条目').count(), 0);
  await generate(more); assert.equal(await more.getByRole('button', { name: '放入目标草稿' }).count(), 0); await more.close(); checks.push('stale pagination and blocked copy only');
  for (const width of [1200, 900, 600, 320]) {
    const geometry = await open('source-issue', width); await ready(geometry); await generate(geometry);
    const measurement = await geometry.evaluate(() => {
      const read = selector => { const el = document.querySelector(selector), b = el.getBoundingClientRect(), s = getComputedStyle(el); return { left: b.left, right: b.right, top: b.top, bottom: b.bottom, width: b.width, height: b.height, clientWidth: el.clientWidth, scrollWidth: el.scrollWidth, paddingLeft: parseFloat(s.paddingLeft), paddingRight: parseFloat(s.paddingRight), display: s.display }; };
      return { width: innerWidth, overflow: document.documentElement.scrollWidth > innerWidth, header: read('.help-center .page-header'), workspace: read('.help-workspace'), list: read('.help-list'), detail: read('.help-detail'), heading: read('.help-detail-heading'), form: read('.help-task form'), target: read('.help-target'), preview: read('.help-preview textarea'), fields: [...document.querySelectorAll('.help-task form>label')].map(el => el.getBoundingClientRect().top) };
    });
    assert.equal(measurement.overflow, false); assert.ok(measurement.preview.right <= measurement.detail.right + 1);
    assert.ok(Math.abs(measurement.header.left - measurement.workspace.left) <= 1);
    assert.ok(Math.abs(measurement.header.right - measurement.workspace.right) <= 1);
    for (const block of [measurement.heading, measurement.form, measurement.preview, measurement.target]) {
      assert.ok(Math.abs(block.left - measurement.detail.left - measurement.detail.paddingLeft - 1) <= 1);
      assert.ok(Math.abs(block.right - measurement.detail.right + measurement.detail.paddingRight + 1) <= 1);
    }
    if (width > 760) {
      assert.ok(measurement.header.height <= 33);
      assert.equal(measurement.fields[0], measurement.fields[1]);
    } else {
      assert.equal(measurement.list.display, 'none');
      await geometry.getByRole('button', { name: '返回列表', exact: true }).click();
      assert.equal(await geometry.locator('.help-detail').isVisible(), false);
      assert.equal(await geometry.locator('.help-list').isVisible(), true);
      assert.equal(await geometry.locator('.help-list>button').first().evaluate(el => el === document.activeElement), true);
      await geometry.keyboard.press('Enter');
      await geometry.getByRole('heading', { name: '检查项目状态', exact: true }).waitFor();
      assert.equal(await geometry.locator('.help-list').isVisible(), false);
      assert.equal(await geometry.locator('.help-detail h2').evaluate(el => el === document.activeElement), true);
    }
    measurements.push(measurement); await geometry.screenshot({ path: resolve(evidence, `help-${width}.png`), fullPage: true }); await geometry.close();
  }
  checks.push('default/minimum/narrow/reflow geometry and pane keyboard focus');
  for (const width of [1200, 320]) {
    const long = await open('long-content', width);
    await long.locator('.help-list>button').first().waitFor();
    if (width <= 760) await long.locator('.help-list>button').first().click();
    await long.locator('.help-detail h2').waitFor();
    writeFileSync(resolve(evidence, `long-measure-${width}.json`), JSON.stringify(await long.evaluate(() => ({width:innerWidth,documentWidth:document.documentElement.scrollWidth,items:[...document.querySelectorAll('.help-center *')].filter(el=>el.clientWidth&&el.scrollWidth>el.clientWidth+1).map(el=>({tag:el.tagName,class:el.className,width:el.clientWidth,scrollWidth:el.scrollWidth,text:el.textContent.slice(0,80)}))})), null, 2));
    await long.screenshot({ path: resolve(evidence, `help-long-${width}.png`), fullPage: true });
    assert.equal(await long.evaluate(() => document.documentElement.scrollWidth > innerWidth || [...document.querySelectorAll('.help-list,.help-detail')].some(el => el.clientWidth && el.scrollWidth > el.clientWidth + 1)), false);
    await long.screenshot({ path: resolve(evidence, `help-long-${width}.png`), fullPage: true }); await long.close();
  }
  checks.push('long titles/source/summary/output remain contained');
  const preference = await open(); await preference.emulateMedia({ colorScheme: 'dark', reducedMotion: 'reduce' }); await ready(preference);
  assert.equal(await preference.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches), true);
  assert.equal(await preference.locator('.help-sections button').first().evaluate(el => getComputedStyle(el).transform), 'none');
  await preference.screenshot({ path: resolve(evidence, 'help-system-dark-reduced-motion.png') }); await preference.close();
  checks.push('system dark preference and reduced motion render using current product palette');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ kind: 'browser-fixture-only', checks, measurements, errors }, null, 2));
  console.log('Help center browser:', checks.length, 'scenarios passed;', evidence);
} finally { await browser.close(); await server.close(); }
