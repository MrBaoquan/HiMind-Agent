import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime, workspace } from './remediation/service-ui-runtime.mjs';

const runtime = createRuntime('desktop-polish');
const frontend = resolve(workspace, 'frontend');
const baseline = process.env.UI_POLISH_BASELINE_FRONTEND;
const desktop = process.env.UI_POLISH_CDP;
const root = baseline || frontend;
const server = await createServer({
  root, configFile: false, cacheDir: runtime.cache, plugins: [react(), {
    name: 'desktop-polish-fixtures',
    enforce: 'pre',
    load(id) {
      if (!baseline) return;
      const path = relative(root, id.split('?')[0]).replaceAll('\\', '/');
      if (path.startsWith('scripts/fixtures/') && path.endsWith('.tsx')) return readFileSync(resolve(frontend, path), 'utf8');
    },
    configureServer(vite) {
      vite.middlewares.use('/__schedule', async (_request, response) => {
        response.setHeader('Content-Type', 'text/html');
        response.end(await vite.transformIndexHtml('/__schedule', '<!doctype html><html lang="zh"><div id="root"></div><script type="module" src="/scripts/fixtures/scheduled-mission.tsx"></script></html>'));
      });
    },
  }],
  server: { host: '127.0.0.1', port: 0, hmr: false },
});
await server.listen();
const base = 'http://127.0.0.1:' + server.httpServer.address().port;
const browser = desktop ? await chromium.connectOverCDP(desktop) : await chromium.launch({ channel: 'msedge' });
let page;
if (desktop) {
  const deadline = Date.now() + 12000;
  do {
    page = browser.contexts().flatMap(context => context.pages()).find(item => item.url().includes('tauri.localhost'))
      ?? browser.contexts().flatMap(context => context.pages())[0];
    if (!page) await delay(150);
  } while (!page && Date.now() < deadline);
  assert.ok(page, 'Could not attach the main WebView2 page');
} else {
  page = await browser.newPage({ reducedMotion: 'reduce' });
}
const checks = [];
const errors = [];
page.on('pageerror', error => errors.push(error.message));
page.setDefaultTimeout(10000);

async function open(path, theme) {
  await page.goto(base + path, { waitUntil: 'domcontentloaded', timeout: 60000 });
  await page.evaluate(theme => {
    document.documentElement.dataset.theme = theme;
    document.documentElement.style.colorScheme = theme;
  }, theme);
}

async function singleFocus(search) {
  await search.focus();
  await page.keyboard.press('Shift+Tab');
  await page.keyboard.press('Tab');
  assert.equal(await search.evaluate(input => input === document.activeElement), true);
  return search.evaluate(async input => {
    // Read after the focus transition so a transparent, zero-spread frame
    // during animation cannot satisfy the visible-ring assertion.
    const wrapper = input.closest('.extension-search-control');
    await Promise.all(wrapper.getAnimations().map(animation => animation.finished.catch(() => {})));
    const inner = getComputedStyle(input);
    const outer = getComputedStyle(wrapper);
    return { outline: inner.outlineStyle, shadow: inner.boxShadow, outer: outer.outlineStyle, outerWidth: outer.outlineWidth };
  });
}

async function dimensions(locator) {
  return locator.evaluate(element => ({
    width: element.clientWidth,
    scrollWidth: element.scrollWidth,
    height: element.clientHeight,
    scrollHeight: element.scrollHeight,
  }));
}

function contained(area, label) {
  assert.ok(area.scrollWidth <= area.width + 1, label + ' ' + JSON.stringify(area));
}

function focusedOnce(value) {
  assert.equal(value.outline, 'none');
  assert.equal(value.shadow, 'none');
  assert.equal(value.outer, 'solid');
  assert.equal(value.outerWidth, '2px');
}

async function desktopAutomation(width, height, theme, shot) {
  await open('/scripts/fixtures/desktop-ui.html?product-preview&page=schedules', theme);
  const plan = page.getByRole('button', { name: /每日发布检查/ }).first();
  if (!await plan.isVisible()) await page.getByRole('button', { name: '主导航', exact: true }).click();
  await plan.click();
  const detail = page.locator('.region-object-content .schedule-detail-panel');
  const inset = await detail.evaluate(panel => {
    const { left, right } = panel.getBoundingClientRect();
    const header = panel.querySelector('.workflow-title-line').getBoundingClientRect();
    const body = panel.querySelector('.workflow-run-context.is-schedule').getBoundingClientRect();
    const scroll = panel.querySelector('.schedule-detail-scroll');
    return { header: header.left - left, body: body.left - left, right: right - body.right,
      clientWidth: scroll.clientWidth, scrollWidth: scroll.scrollWidth };
  });
  const expected = width < 900 ? 16 : 24;
  assert.ok(Math.abs(inset.header - expected) <= 1, JSON.stringify(inset));
  assert.ok(Math.abs(inset.body - inset.header) <= 1 && inset.right >= expected - 1, JSON.stringify(inset));
  assert.ok(inset.scrollWidth <= inset.clientWidth + 1, JSON.stringify(inset));
  await shot('schedule-in-desktop');
  await detail.getByRole('button', { name: '编辑', exact: true }).click();
  const editor = await detail.evaluate(panel => {
    const left = panel.getBoundingClientRect().left;
    const form = panel.querySelector('.schedule-detail-scroll .workflow-start-form');
    const save = panel.querySelector('.schedule-actions-sticky .btn-primary');
    return { form: form.getBoundingClientRect().left - left, save: save.getBoundingClientRect().left - left };
  });
  assert.ok(Math.abs(editor.form - expected) <= 1 && Math.abs(editor.save - expected) <= 1, JSON.stringify(editor));
  await shot('schedule-edit-in-desktop');
  await detail.getByRole('button', { name: '取消', exact: true }).click();
  const library = page.getByRole('button', { name: '工作流', exact: true }).first();
  await library.click();
  const search = page.getByRole('searchbox', { name: '搜索工作流' });
  if (!await search.isVisible() && width < 900) await page.getByRole('button', { name: '主导航', exact: true }).click();
  await page.getByRole('tab', { name: /^工作流/ }).first().click();
  assert.equal(await search.evaluate(input => Boolean(input.closest('.product-workspace') && document.documentElement.dataset.visualStyle)), true);
  await search.click();
  const focus = await singleFocus(search);
  focusedOnce(focus);
  await shot('workflow-search-in-desktop');
  await page.getByRole('tab', { name: /^运行记录/ }).click();
  const run = page.locator('.workflow-run-list > button').first();
  await run.click();
  const hero = page.locator('.region-object-content .workflow-run-hero');
  const runInset = await hero.evaluate(element => {
    const panel = element.closest('.workflow-detail-panel');
    return element.getBoundingClientRect().left - panel.getBoundingClientRect().left;
  });
  assert.ok(Math.abs(runInset - expected) <= 1, `Run title inset: ${runInset}`);
  checks.push({ scene: 'desktop-automation', width, height, theme, inset, editor, focus, runInset });
}

try {
  for (const [width, height] of [[1280, 820], [1024, 768], [360, 680]]) {
    for (const theme of ['light', 'dark']) {
      await page.setViewportSize({ width, height });
      await page.emulateMedia({ colorScheme: theme });
      const shot = name => page.screenshot({ path: resolve(runtime.directory, [name, width, height, theme].join('-') + '.png'), animations: 'disabled' });
      const marketPath = '/scripts/fixtures/extension-search.html?ui-polish=market';
      await open(marketPath, theme);
      const item = page.locator('.market-item').first();
      await item.waitFor();
      const icon = await item.evaluate(row => {
        const frame = row.querySelector('.extension-icon-frame').getBoundingClientRect();
        const badge = row.querySelector('.extension-icon-type-badge').getBoundingClientRect();
        const text = row.querySelector('.market-item-copy').getBoundingClientRect();
        return { size: frame.width, frameRight: frame.right, badgeRight: badge.right, textLeft: text.left };
      });
      const marketFocus = await singleFocus(page.getByRole('searchbox', { name: '搜索扩展' }));
      await item.click();
      await page.locator('.extension-version-row').getByText('v1.4.1', { exact: true }).waitFor();
      await shot('market');
      if (!baseline) {
        focusedOnce(marketFocus);
        assert.equal(icon.size, 32);
        assert.ok(Math.max(icon.frameRight, icon.badgeRight) <= icon.textLeft, JSON.stringify(icon));
        assert.equal(await page.getByRole('button', { name: '安装 v1.4.1', exact: true }).count(), 1);
        await page.getByText(/默认只读取数据/).waitFor();
        if (await page.getByRole('dialog').isVisible()) await page.keyboard.press('Escape');
        await page.getByRole('tab', { name: /^插件/ }).click();
        assert.equal(await page.getByText('技能市场暂不可用').count(), 0);
        await page.getByRole('tab', { name: /^技能/ }).click();
        await page.evaluate(() => window.extensionFixture.allowMarketRecovery());
        await page.getByRole('button', { name: '重试目录' }).click();
        assert.equal(await page.getByText('技能市场暂不可用').count(), 0);
        await page.getByRole('searchbox', { name: '搜索技能' }).fill('没有匹配的长关键词'.repeat(12));
        await page.getByText('没有匹配的扩展', { exact: true }).waitFor();
      }
      checks.push({ scene: 'market', width, height, theme, icon, focus: marketFocus });

      await open('/__schedule?ui-polish', theme);
      const plan = page.getByRole('button', { name: /开源热榜日报/ }).first();
      await plan.click();
      await page.getByText(/本次没有采集到任何仓库/).first().waitFor();
      await shot('schedule');
      if (!baseline) {
        const outcome = page.locator('.schedule-last-result');
        contained(await dimensions(outcome), 'schedule result');
        await outcome.getByText('原始诊断', { exact: true }).click();
        await outcome.getByText(/plugin capability tech-radar.collect failed/).waitFor();
        await outcome.getByRole('button', { name: '复制诊断' }).focus();
        await page.keyboard.press('Enter');
        await outcome.getByRole('status').waitFor();
        await outcome.getByRole('button', { name: '查看失败运行' }).click();
        assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-workflow-run')), 'fixture-failed-run');
      }
      checks.push({ scene: 'schedule', width, height, theme });

      await open('/scripts/fixtures/extension-search.html?ui-polish=workflow', theme);
      const workflowFocus = await singleFocus(page.getByRole('searchbox', { name: '搜索工作流' }));
      await shot('workflow-search');
      if (!baseline) {
        focusedOnce(workflowFocus);
        await page.getByRole('button', { name: /用名称显示角色的工作流/ }).first().click();
        await page.locator('.workflow-process-node-meta').filter({ hasText: '发布复核员' }).waitFor();
        const back = page.getByRole('button', { name: '返回列表', exact: true });
        if (await back.isVisible()) await back.click();
        const broken = page.getByRole('button', { name: /broken-package/ });
        await broken.focus();
        await page.keyboard.press('Enter');
        await page.getByText('依赖插件内容已变化', { exact: true }).waitFor();
        assert.equal(await page.locator('.workflow-list-issue details').count(), 0);
      }
      await shot('workflow');
      if (!baseline) {
        await page.getByRole('button', { name: '重试读取' }).click();
        await page.locator('.workflow-list-issue').waitFor({ state: 'detached' });
      }
      checks.push({ scene: 'workflow', width, height, theme, focus: workflowFocus });

      const conversation = '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&ui-polish';
      await open(conversation + '&native-extensions', theme);
      const capability = page.getByRole('button', { name: '使用能力', exact: true });
      await capability.click();
      const dialog = page.getByRole('dialog', { name: '使用能力', exact: true });
      await dialog.getByText(/长技能名称/).first().waitFor();
      const results = dialog.locator('.conversation-capability-results');
      const pickerArea = await dimensions(dialog);
      await shot('capability-picker');
      if (!baseline) {
        contained(pickerArea, 'capability dialog');
        const resultArea = await dimensions(results);
        contained(resultArea, 'capability results');
        assert.ok(resultArea.scrollHeight > resultArea.height);
        const input = dialog.getByRole('searchbox');
        const searchTop = (await input.boundingBox()).y;
        await results.evaluate(element => { element.scrollTop = element.scrollHeight; });
        assert.equal((await input.boundingBox()).y, searchTop);
        await input.fill('没有匹配的长关键词'.repeat(16));
        await dialog.getByText('没有匹配的能力').waitFor();
        await page.keyboard.press('Escape');
        assert.equal(await input.inputValue(), '');
        await page.keyboard.press('ArrowDown');
        assert.ok(await results.locator(':focus').count());
        await page.keyboard.press('Tab');
        assert.ok(await dialog.evaluate(element => element.contains(document.activeElement)));
        await page.keyboard.press('Escape');
        assert.ok(await capability.evaluate(element => element === document.activeElement));
      }
      checks.push({ scene: 'capability-picker', width, height, theme, area: pickerArea });

      await open(conversation + '&conversation-tools', theme);
      const tools = baseline ? page.getByLabel('技能与工具', { exact: true }) : page.getByRole('button', { name: '会话操作', exact: true });
      await tools.click();
      if (!baseline) {
        await page.getByRole('menuitem', { name: '工具与工作区', exact: true }).click();
        await page.getByRole('menuitem', { name: '技能与工具', exact: true }).click();
      }
      const inspector = page.getByRole('region', { name: '技能与工具详情' });
      await inspector.getByText('未发现的诊断技能', { exact: true }).waitFor();
      const toolsArea = await dimensions(inspector);
      const toolsHit = await inspector.evaluate(element => {
        const rect = element.getBoundingClientRect();
        return [rect.top + 12, rect.bottom - 12].every(y =>
          [rect.left + 12, rect.right - 12].every(x => element.contains(document.elementFromPoint(x, y))));
      });
      await shot('session-tools');
      if (!baseline) {
        contained(toolsArea, 'tools dialog');
        assert.ok(toolsHit, 'Tools inspector receives pointer input at all four corners');
        assert.equal(await inspector.locator('article strong').first().textContent(), '未发现的诊断技能');
        const input = inspector.getByRole('searchbox');
        assert.ok(await input.evaluate(element => element === document.activeElement));
        await input.fill('没有匹配的长路径'.repeat(16));
        await inspector.getByText('没有匹配的技能').waitFor();
        await page.keyboard.press('Escape');
        await page.keyboard.press('Escape');
        assert.ok(await tools.evaluate(element => element === document.activeElement));
      }
      checks.push({ scene: 'session-tools', width, height, theme, area: toolsArea, cornersReachable: toolsHit });
      if (!baseline) await desktopAutomation(width, height, theme, shot);
    }
  }
  assert.deepEqual(errors, []);
  console.log(JSON.stringify({ checks: checks.length, evidence: runtime.directory, baseline: Boolean(baseline), desktop: Boolean(desktop) }));
} catch (error) {
  await page.screenshot({ path: resolve(runtime.directory, 'failure.png'), timeout: 3500 }).catch(() => {});
  throw error;
} finally {
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ checks, errors, baseline: Boolean(baseline), desktop: Boolean(desktop) }, null, 2));
  await browser.close();
  await server.close();
}
