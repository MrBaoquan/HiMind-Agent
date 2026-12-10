import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime, workspace } from './remediation/service-ui-runtime.mjs';

const runtime = createRuntime('mission-workbench', { shortTemporary: true });
const evidence = process.env.COLLABORATION_WORKBENCH_EVIDENCE || runtime.directory;
mkdirSync(evidence, { recursive: true });
const server = await createServer({ root: resolve(workspace, 'frontend'), configFile: false, cacheDir: runtime.cache,
  plugins: [react()], server: { host: '127.0.0.1', port: 0 } });
const report = { provenance: 'production React and in-memory Mission DTOs', assertions: [], geometry: [], performance: [], pageErrors: [] };
let browser, page;
try {
  await server.listen();
  browser = await chromium.launch({ headless: true, channel: 'msedge' });
  report.browser = browser.version();
  page = await browser.newPage({ viewport: { width: 1440, height: 900 }, reducedMotion: 'reduce' });
  await page.clock.install();
  page.on('pageerror', error => report.pageErrors.push(error.message));
  const fixtureUrl = 'http://127.0.0.1:' + server.httpServer.address().port + '/scripts/fixtures/collaboration-workbench.html';
  await page.goto(fixtureUrl);
  const view = name => page.getByRole('tab', { name, exact: true });
  const input = page.getByRole('textbox', { name: '发给协调助手的消息' });
  const section = page.locator('.mission-visual-workbench');
  const tools = section.locator('.mission-more-actions');
  const node = id => page.locator('[data-graph-task="' + id + '"]');
  const metric = name => section.locator('.mission-header-metrics > div').filter({ hasText: name }).locator('dd');
  const details = () => page.getByRole('button', { name: '关闭任务详情', exact: true });
  const action = name => page.getByRole('button', { name, exact: true });
  const refresh = async () => {
    if (await tools.getAttribute('open') === null) await tools.locator('summary').click();
    await tools.getByRole('button', { name: '刷新任务', exact: true }).click();
  };
  const scene = async name => {
    await page.evaluate(name => window.workbenchFixture.setScene(name), name);
    await refresh();
    await page.waitForFunction(() => !document.querySelector('.mission-actions-menu button:last-child')?.textContent.includes('刷新中'));
  };
  async function capture(name) {
    report.geometry.push(await page.evaluate(name => {
      const panel = document.querySelector('.mission-workspace-main');
      return { name, width: innerWidth, height: innerHeight, documentWidth: document.documentElement.scrollWidth,
        panel: panel ? { width: panel.clientWidth, scrollWidth: panel.scrollWidth } : null };
    }, name));
    await page.screenshot({ path: resolve(evidence, name + '.png') });
  }
  const passed = label => { report.assertions.push(label); console.log('PASS ' + label); };
  await view('总览').waitFor();
  const overview = page.getByRole('tabpanel', { name: '总览', exact: true });
  const joiningTask = overview.locator('[data-overview-task=qa]');
  assert.equal(await view('总览').getAttribute('aria-selected'), 'true');
  assert.match(await page.locator('.mission-current-action').innerText(), /下一步.*2 项执行中/s);
  assert.equal(await metric('实际运行').innerText(), '2');
  assert.equal(await metric('已验收').innerText(), '0/3');
  assert.equal(await page.locator('.mission-overview-task-list [data-overview-task]').count(), 3);
  await joiningTask.getByRole('button', { name: '界面导航与交互反馈', exact: true }).click();
  await page.getByRole('complementary', { name: '界面导航与交互反馈' }).waitFor();
  await details().click();
  await capture('overview-parallel-light');
  await joiningTask.getByRole('button', { name: '查看该任务的执行记录', exact: true }).click();
  assert.equal(await view('执行时间线').getAttribute('aria-selected'), 'true');
  assert.equal(await page.locator('[data-timeline-task=qa]').getAttribute('open'), '');
  await page.locator('[data-timeline-task=qa]').getByRole('button', { name: /查看来源运行/ }).waitFor();
  assert.equal(await page.locator('.mission-workspace-aside').count(), 0);
  await view('协调对话').click();
  await input.fill('待发送的离线需求草稿');
  await view('协调对话').focus();
  const begin = performance.now();
  await page.keyboard.press('ArrowRight');
  await node('qa').waitFor();
  report.performance.push({ scene: 'first graph draw (Vite lazy chunk, Playwright round trip)', tasks: 3, elapsedMs: performance.now() - begin });
  assert.equal(await page.locator('polyline[data-edge-to=qa]').count(), 2);
  assert.equal(await page.locator('.mission-graph-positions polyline').count(), 2);
  await node('qa').focus();
  await page.keyboard.press('Enter');
  const aside = page.getByRole('complementary', { name: '整合与独立验收' });
  await aside.waitFor();
  assert.equal(await page.locator('.mission-graph-positions polyline.is-upstream').count(), 2);
  assert.match(await aside.innerText(), /界面导航与交互反馈.*内容数据适配与存储/s);
  await capture('parallel-light');
  await page.keyboard.press('Escape');
  assert.equal(await node('qa').evaluate(el => el === document.activeElement), true);
  await view('协调对话').click();
  assert.equal(await input.inputValue(), '待发送的离线需求草稿');
  await input.fill('为什么测试还没开始');
  await action('发送').click();
  await page.waitForFunction(() => !document.querySelector('.mission-coordination textarea').value);
  assert.equal(await page.evaluate(() => window.workbenchFixture.revision), 3);
  assert.match(await page.locator('.mission-conversation').innerText(), /询问未修改计划/);
  passed('overview default, progress/responsibility split, dependency/run trace, original draft, same-plan question and keyboard return');

  await scene('failed');
  await view('总览').click();
  assert.equal(await overview.locator('[data-overview-task]').first().getAttribute('data-overview-task'), 'data');
  await overview.locator('[data-overview-task=data]').getByRole('button', { name: '查看该任务的执行记录', exact: true }).waitFor();
  await view('任务图').click();
  const blockedBanner = page.getByRole('region', { name: '当前前置阻塞' });
  await blockedBanner.getByRole('button', { name: '聚焦阻塞分支', exact: true }).click();
  assert.equal(await page.locator('.mission-graph-positions [data-focus-node=true]').count(), 1);
  assert.equal(await page.locator('.mission-graph-positions [data-upstream=true]').count(), 2);
  await blockedBanner.getByRole('button', { name: '界面导航与交互反馈', exact: true }).click();
  await node('qa').click();
  assert.match(await aside.innerText(), /内容数据适配与存储/);
  assert.equal(await metric('实际运行').innerText(), '1');
  await capture('blocked-light');
  await details().click();
  await scene('invalid-dependencies');
  await page.getByText('查看计划依赖问题', { exact: true }).click();
  assert.match(await page.locator('.mission-graph-warning').innerText(), /依赖成环/);
  assert.match(await page.locator('.mission-graph-warning').innerText(), /缺少前置任务 missing/);
  assert.equal(await page.locator('polyline[data-edge-from=missing]').count(), 0);
  await scene('single');
  assert.equal(await page.locator('.mission-graph-node').count(), 1);
  assert.equal(await page.locator('.mission-graph-positions polyline').count(), 0);
  passed('failed dependency, missing edge, cycle and single disconnected task');

  await scene('verification');
  assert.equal(await metric('其中独立验收').innerText(), '1');
  await view('总览').click();
  await joiningTask.getByRole('button', { name: '查看该任务的执行记录', exact: true }).waitFor();
  await joiningTask.getByRole('button', { name: '查看独立验收', exact: true }).waitFor();
  assert.match(await page.locator('.mission-current-action').innerText(), /独立验收|核验/);
  await view('交付').click();
  assert.equal(await metric('实际运行').innerText(), '1');
  assert.equal(await page.locator('.mission-matrix tbody tr').count(), 3);
  await page.getByRole('button', { name: /整合与独立验收 · 独立验收 · 独立验收中/ }).click();
  await aside.waitFor();
  assert.equal(await aside.locator('.mission-task-evidence-entry').filter({ has: page.locator('summary').filter({ hasText: /^独立验收$/ }) }).first().getAttribute('open'), '');
  await capture('verification-light');
  await aside.getByRole('button', { name: '查看时间线' }).click();
  const lane = page.locator('[data-timeline-task=qa]');
  assert.equal(await lane.getAttribute('open'), '');
  await lane.getByText('未上报', { exact: true }).first().waitFor();
  const nativeVerificationEvent = lane.getByRole('button', { name: /核验|验证|验收/ }).first();
  await nativeVerificationEvent.click();
  assert.match(await aside.innerText(), /记录已开始独立验收/);
  assert.equal(await action('重新核验同一实现').count(), 0);
  await details().click();
  const reviewRun = lane.locator('[data-run-id=verify-qa]');
  const nativeLog = reviewRun.getByRole('region', { name: '原生事件', exact: true });
  await nativeLog.getByRole('button', { name: '读取原生事件', exact: true }).click();
  await nativeLog.getByText('原生轮次已开始', { exact: true }).waitFor();
  assert.match(await nativeLog.innerText(), /VERIFY · 尝试 2/);
  await page.evaluate(() => { window.workbenchFixture.foreignNativePage = true; });
  await nativeLog.getByRole('button', { name: '读取下一页原生事件' }).click();
  await nativeLog.getByRole('status').filter({ hasText: '原生记录归属不匹配' }).waitFor();
  assert.equal(await nativeLog.getByText('退出码 0').count(), 0);
  await page.evaluate(() => { window.workbenchFixture.foreignNativePage = false; });
  await nativeLog.getByRole('button', { name: '重新读取原生事件' }).click();
  await nativeLog.getByRole('button', { name: '读取下一页原生事件' }).click();
  await nativeLog.getByText('退出码 0', { exact: true }).waitFor();
  await capture('native-execution-timeline');
  await reviewRun.getByRole('button', { name: '查看来源运行' }).click();
  assert.equal(await page.evaluate(() => window.workbenchFixture.openRun), 'verify-qa');
  await view('任务图').click();
  await scene('repair');
  assert.equal(await page.locator('.mission-graph-node').count(), 3);
  await node('ui').click();
  assert.match(await page.getByRole('complementary', { name: '修复交付验收问题' }).innerText(), /返工谱系与历史/);
  await details().click();
  await action('展开尝试').click();
  await page.waitForFunction(() => document.querySelectorAll('.mission-graph-node').length !== 3);
  assert.equal(await page.locator('.mission-graph-node').count(), 4, await page.locator('.mission-graph-node').evaluateAll(nodes => nodes.map(node => node.getAttribute('data-graph-task'))));
  await view('交付').click();
  assert.equal(await page.locator('.mission-matrix tbody tr').count(), 3);
  passed('live verification, bound native paging and foreign-page rejection, source links and stable repair denominator');

  await scene('same-review');
  await view('任务图').click();
  await node('ui').click();
  await action('重新核验同一实现').click();
  await page.waitForFunction(() => window.workbenchFixture.recheck);
  const retry = await page.evaluate(() => window.workbenchFixture.recheck);
  assert.equal(retry[0], 'fixture-workbench');
  assert.equal(retry[1], 'ui');
  assert.equal(retry[2].expected_verification_run_id, 'same-reviewer');
  assert.equal(retry[2].expected_plan_sha256, 'plan3');
  await details().click();
  passed('same-delivery recheck calls the original task and review run');

  await scene('confirmation');
  await action('查看并确认变更').click();
  const change = page.locator('.mission-change-review');
  assert.match(await change.innerText(), /当前 r3 → 提案 r4/);
  assert.match(await change.innerText(), /新增访问授权/);
  assert.ok(await action('确认并应用这项变更').isEnabled());
  await page.evaluate(() => window.workbenchFixture.setConfirmationContext('conflict'));
  await refresh();
  await action('确认并应用这项变更').waitFor({ state: 'hidden' });
  await page.evaluate(() => window.workbenchFixture.setConfirmationContext('current'));
  await refresh();
  await action('确认并应用这项变更').click();
  await page.waitForFunction(() => window.workbenchFixture.revision === 4);
  await action('确认并应用这项变更').waitFor({ state: 'hidden' });
  await scene('approval');
  await action('审查计划与访问范围').click();
  assert.equal(await page.getByRole('tabpanel', { name: '执行计划' }).count(), 1);
  await details().click();
  passed('proposal compares current revision, explicit authorization, stale rejection and one apply');

  await scene('failure-waiting');
  assert.match(await page.locator('.mission-current-action').innerText(), /查看失败原因与交付证据/);
  await action('查看失败原因').click();
  assert.match(await page.locator('.mission-selected-task').innerText(), /必需检查退出码 1/);
  assert.equal(await metric('待你处理').innerText(), '1');
  await details().click();
  await scene('budget');
  assert.equal(await metric('待你处理').innerText(), '1');
  await action('增加预算并继续').click();
  await page.getByRole('dialog').getByLabel('追加 Token', { exact: true }).waitFor();
  await page.keyboard.press('Escape');
  await scene('environment');
  assert.ok(await action('处理命令环境').isVisible());
  assert.equal(await action('续跑未完成任务').count(), 0);
  await scene('continuation');
  await tools.locator('summary').click();
  await action('审阅候选续跑授权').click();
  await page.getByText('原候选续跑审批已批准，可以应用授权。', { exact: true }).waitFor();
  await tools.locator('summary').click();
  await action('应用已批准的候选授权').click();
  await page.getByText('候选续跑授权已生效，任务保持暂停。核对后可恢复未完成工作。', { exact: true }).waitFor();
  await action('续跑未完成任务').click();
  await page.getByText('候选续跑授权已生效，任务保持暂停。核对后可恢复未完成工作。', { exact: true }).waitFor({ state: 'hidden' });
  assert.equal(await page.locator('.mission-current-action').getByRole('button', { name: '续跑未完成任务' }).count(), 0);
  await scene('continuation-error');
  await tools.locator('summary').click();
  await action('审阅候选续跑授权').click();
  await page.waitForTimeout(150);
  if (!(await page.locator('.error[role=alert]').count())) console.log('continuation review after click: ' + await section.innerText());
  await page.getByRole('alert').filter({ hasText: 'Fixture continuation contract rejected' }).waitFor();
  passed('failed execution, budget dialog, environment gate, existing continuation approval, resume and rejected review');

  const reflowStart = performance.now();
  await scene('many');
  await view('任务图').click();
  if (await action('聚合交付').isVisible()) await action('聚合交付').click();
  await action('放大任务图').click();
  const viewport = page.locator('.mission-graph-viewport');
  assert.equal(await page.locator('.mission-graph-node').count(), 68);
  report.performance.push({ scene: 'topology revision render, including fixture scene and interactions', tasks: 68, elapsedMs: performance.now() - reflowStart });
  await viewport.evaluate(el => { el.scrollTop = 450; });
  const readCanvas = () => viewport.evaluate(el => ({ scrollY: el.scrollTop, width: el.scrollWidth,
    x: el.querySelector('[data-graph-task=qa]').style.left, y: el.querySelector('[data-graph-task=qa]').style.top }));
  const before = await readCanvas();
  const incremental = performance.now();
  await page.evaluate(() => window.workbenchFixture.updateTaskStatus('data', 'failed'));
  await refresh();
  await page.waitForFunction(() => document.querySelector('[data-graph-task=data]').dataset.state === 'failed');
  const after = await readCanvas();
  assert.deepEqual(after, before);
  await view('协调对话').click();
  await view('任务图').click();
  assert.deepEqual(await readCanvas(), after);
  report.performance.push({ scene: 'incremental snapshot to rendered geometry, including browser interactions', tasks: 68,
    elapsedMs: performance.now() - incremental });
  const cdp = await page.context().newCDPSession(page);
  const heap = await cdp.send('Runtime.getHeapUsage');
  await cdp.detach();
  assert.ok(heap.usedSize > 0 && heap.totalSize >= heap.usedSize);
  report.performance.push({ scene: '68-node canvas memory', usedBytes: heap.usedSize, committedBytes: heap.totalSize,
    provenance: 'Chromium target JavaScript heap via DevTools' });

  for (const [width, height] of [[1440, 900], [1024, 720], [768, 640], [420, 680], [360, 680], [320, 680]]) {
    await page.setViewportSize({ width, height });
    await page.emulateMedia({ colorScheme: 'dark' });
    await page.evaluate(() => { document.documentElement.dataset.theme = 'dark'; document.documentElement.style.colorScheme = 'dark'; });
    await scene('long-content');
    await node('qa').click();
    if (width <= 768) {
      const dialog = page.getByRole('dialog');
      await dialog.waitFor();
      for (let iteration = 0; iteration < 6; iteration++) {
        await page.keyboard.press('Tab');
        assert.ok(await dialog.evaluate(el => el.contains(document.activeElement)));
      }
      assert.notEqual(await dialog.evaluate(el => getComputedStyle(el).backgroundColor), 'rgba(0, 0, 0, 0)');
      await capture('drawer-dark-' + width);
    }
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => document.activeElement?.dataset.graphTask === 'qa');
  }
  assert.ok(report.geometry.every(item => item.documentWidth <= item.width + 1));
  passed('status refresh preserves layout and scrolling, long titles and narrow modal keyboard containment');

  await page.setViewportSize({ width: 1440, height: 900 });
  await view('总览').click();
  await scene('completed');
  assert.equal(await view('总览').getAttribute('aria-selected'), 'true');
  assert.equal(await metric('已验收').innerText(), '3/3');
  await capture('overview-completed-light');
  await view('交付').click();
  const outputs = page.getByRole('region', { name: '工作区成果', exact: true });
  assert.equal(await outputs.getByRole('button', { name: '查看 src/data', exact: true }).count(), 0);
  await outputs.getByRole('button', { name: '查看 src/ui', exact: true }).click();
  await outputs.getByText('Verified readable output', { exact: true }).waitFor();
  assert.equal(await outputs.getByRole('button', { name: '收起 src/ui', exact: true }).count(), 1);
  assert.match(await outputs.innerText(), /Verified readable output/);
  assert.deepEqual(await page.evaluate(() => window.workbenchFixture.lastRead), { workspace: 'F:/fixture/exhibit', path: 'src/ui' });
  await capture('completed-readable-output');
  passed('completed verified output opens only a plan-approved workspace file');
  await page.getByRole('table', { name: '' }).first().waitFor();
  await page.locator('.mission-workflow-save summary').click();
  await action('保存到我的能力').click();
  await page.waitForFunction(() => window.workbenchFixture.savedWorkflow?.missionId === 'fixture-workbench');

  await page.evaluate(() => {
    window.workbenchFixture.setScene('long-content');
    window.workbenchFixture.addMessages(30);
    window.workbenchFixture.addClarification();
  });
  await refresh();
  await view('协调对话').click();
  await action('这是明确执行要求').waitFor();
  assert.ok(await action('只是询问').isEnabled());
  const transcript = page.locator('.mission-conversation');
  await transcript.evaluate(element => { element.scrollTop = 320; });
  const point = await transcript.evaluate(element => element.scrollTop);
  await view('任务图').click();
  await view('协调对话').click();
  assert.equal(await transcript.evaluate(element => element.scrollTop), point);
  passed('completion leaves the reading view, workflow export and clarified requests use the original routes');

  await page.evaluate(() => {
    window.workbenchFixture.setScene('empty');
    window.workbenchFixture.switchMission('other-mission');
  });
  await page.locator('[data-mission-id=other-mission]').waitFor();
  await view('执行时间线').click();
  assert.match(await page.getByRole('tabpanel', { name: '执行时间线' }).innerText(), /暂无执行事件/);
  await page.evaluate(() => window.workbenchFixture.switchMission('fixture-workbench'));
  await page.locator('[data-mission-id=fixture-workbench]').waitFor();
  await scene('incomplete');
  assert.equal(await metric('实际运行').innerText(), '—');
  await view('执行时间线').click();
  assert.match(await page.getByRole('tabpanel', { name: '执行时间线' }).innerText(), /历史(尚未完整读取|完整性待确认)/);
  await view('协调对话').click();
  await input.fill('等待状态核对');
  assert.ok(await action('发送').isDisabled());
  await scene('disconnected');
  assert.match(await section.innerText(), /连接中断/);
  await scene('waiting');
  await view('总览').click();
  assert.equal(await view('总览').getAttribute('aria-selected'), 'true');
  await page.evaluate(() => window.workbenchFixture.setConfirmationContext('unknown'));
  await refresh();
  assert.match(await page.locator('.mission-current-action').innerText(), /核对前不重试.*由你核对原执行/s);
  await overview.getByRole('button', { name: '查看该任务的执行记录', exact: true }).first().waitFor();
  await scene('waiting');
  assert.equal(await metric('实际运行').innerText(), '1');
  await page.getByRole('button', { name: /查看依赖/ }).waitFor();
  await page.evaluate(() => window.workbenchFixture.holdNextSnapshot());
  await refresh();
  await page.waitForFunction(() => window.workbenchFixture.snapshotHeld);
  await page.clock.runFor(21000);
  await page.getByText('快照已过期', { exact: false }).waitFor();
  assert.equal(await metric('实际运行').innerText(), '—');
  await page.evaluate(() => window.workbenchFixture.releaseSnapshot());
  await page.getByText('快照已过期', { exact: false }).waitFor({ state: 'hidden' });
  assert.equal(await metric('实际运行').innerText(), '1');
  await page.evaluate(() => window.workbenchFixture.holdNextSnapshot());
  await refresh();
  await page.waitForFunction(() => window.workbenchFixture.snapshotHeld);
  await page.evaluate(() => window.workbenchFixture.switchMission('other-mission'));
  await page.locator('[data-mission-id=other-mission]').waitFor();
  await page.evaluate(() => window.workbenchFixture.releaseSnapshot());
  assert.equal(await page.locator('[data-mission-id=fixture-workbench]').count(), 0);
  await view('协调对话').click();
  assert.equal(await input.inputValue(), '');
  assert.deepEqual(report.pageErrors, []);
  passed('incomplete, expired and disconnected snapshots disable actions, late Mission response cannot replace current view');

  await page.setViewportSize({ width: 1280, height: 820 });
  await page.goto(fixtureUrl);
  await page.evaluate(async () => {
    sessionStorage.removeItem('himind:mission-graph:fixture-workbench');
    (await import('/src/appearance/store.ts')).updateAppearance({ styleId: 'himind', colorMode: 'light' });
  });
  await view('总览').waitFor();
  await view('协调对话').click();
  const sidebar = page.locator('#shell-sidebar');
  const search = sidebar.getByRole('textbox', { name: '搜索任务' });
  const status = sidebar.getByRole('combobox', { name: '任务状态筛选' });
  const title = sidebar.getByRole('button', { name: '展项体验升级 · 桌面协作工作台', exact: true });
  await search.fill('展项');
  await status.selectOption('running');
  await title.waitFor();
  assert.equal(await title.getAttribute('aria-current'), 'true');
  const filters = sidebar.locator('summary[aria-label="更多筛选"]');
  await filters.click();
  await sidebar.getByRole('combobox', { name: '工作区筛选' }).selectOption('f:/fixture/exhibit');
  await sidebar.getByRole('combobox', { name: '任务类型' }).selectOption('mission');
  await capture('shell-task-filters-1280');
  await filters.click();
  await input.fill('从列表返回后保留这条中文草稿');
  await view('任务图').click();
  await page.locator('.mission-graph-viewport').waitFor();
  assert.equal(await page.locator('polyline[data-edge-to=qa]').count(), 2);
  await capture('shell-task-graph-1280');
  await view('执行时间线').click();
  await page.getByRole('tabpanel', { name: '执行时间线' }).waitFor();
  assert.ok(await page.getByRole('region', { name: '近期关键变化' }).isVisible());
  await page.getByLabel('显示技术事件').check();
  const uiTimelineLane = page.locator('[data-timeline-task=ui]');
  await uiTimelineLane.locator('summary').click();
  assert.equal(await uiTimelineLane.locator('.mission-timeline-run').first().getByRole('button', { name: /查看来源运行/ }).count(), 1);
  await capture('shell-task-timeline-1280');
  await view('交付').click();
  await page.getByRole('tabpanel', { name: '交付' }).waitFor();
  await capture('shell-task-delivery-1280');
  const drawer = page.getByRole('dialog', { name: '任务列表', exact: true });
  for (const [width, height, styleId, colorMode] of [
    [1440, 900, 'himind', 'light'], [1024, 680, 'graphite', 'dark'],
    [760, 680, 'paper', 'light'], [360, 680, 'himind', 'dark'], [1024, 360, 'paper', 'dark'],
  ]) {
    await page.setViewportSize({ width, height });
    await page.evaluate(async prefs => (await import('/src/appearance/store.ts')).updateAppearance(prefs), { styleId, colorMode });
    if (width < 900) {
      await page.getByRole('button', { name: '显示任务列表', exact: true }).press('Enter');
      await drawer.waitFor();
      assert.equal(await title.getAttribute('aria-current'), 'true');
    }
    const geometry = await sidebar.evaluate(element => ({
      width: element.clientWidth, scrollWidth: element.scrollWidth,
      listWidth: element.querySelector('.task-list-scroll').clientWidth,
      listScrollWidth: element.querySelector('.task-list-scroll').scrollWidth,
      docWidth: document.documentElement.scrollWidth,
    }));
    assert.ok(geometry.scrollWidth <= geometry.width + 1 && geometry.listScrollWidth <= geometry.listWidth + 1 && geometry.docWidth <= width + 1, JSON.stringify(geometry));
    assert.equal(await search.inputValue(), '展项');
    assert.equal(await status.inputValue(), 'running');
    await capture('shell-' + styleId + '-' + colorMode + '-' + width + 'x' + height);
    if (width < 900) {
      await page.keyboard.press('Escape');
      await drawer.waitFor({ state: 'hidden' });
      await page.waitForFunction(() => document.activeElement?.classList.contains('app-sidebar-toggle'));
    }
  }
  await page.setViewportSize({ width: 360, height: 680 });
  await action('返回任务列表').press('Enter');
  await drawer.waitFor();
  await title.press('Enter');
  await drawer.waitFor({ state: 'hidden' });
  await view('协调对话').click();
  await input.waitFor();
  assert.equal(await input.inputValue(), '从列表返回后保留这条中文草稿');
  await view('任务图').click();
  await page.locator('.mission-graph-list').waitFor();
  await node('qa').press('Enter');
  await page.getByRole('dialog', { name: '整合与独立验收' }).waitFor();
  await page.keyboard.press('Escape');
  assert.equal(await node('qa').evaluate(element => element === document.activeElement), true);
  passed('Shell task list, scoped filters, same Mission draft, responsive themes and narrow keyboard return');

  await page.setViewportSize({ width: 1920, height: 1032 });
  await page.goto(fixtureUrl + '?history');
  await view('协调对话').click();
  await input.waitFor();
  await input.fill('任务结束前的草稿');
  await scene('empty');
  await page.evaluate(() => window.workbenchFixture.setConfirmationContext('canceled'));
  await refresh();
  await section.locator('.mission-detail-head').getByText('已取消', { exact: true }).waitFor();
  assert.equal(await input.count(), 0);
  await page.getByRole('heading', { name: '任务目标', exact: true }).waitFor();
  await page.getByText('这项任务没有协调消息。', { exact: true }).waitFor();
  const draft = page.getByText('未发送草稿', { exact: true });
  await draft.click();
  await page.getByText('任务结束前的草稿', { exact: true }).waitFor();
  await draft.click();
  await section.locator('.mission-back').click();
  await page.locator('.mission-task-entry').first().waitFor();
  const updatedFilter = sidebar.getByRole('combobox', { name: '任务状态筛选' });
  await updatedFilter.waitFor();
  assert.match(await updatedFilter.locator('option:checked').innerText(), /全部 ·/);
  await page.evaluate(() => window.workbenchFixture.bumpUpdate());
  await page.locator('.mission-task-entry .mission-list-updated').waitFor();
  assert.equal(await sidebar.getByText('有更新', { exact: true }).count(), 1);
  await updatedFilter.selectOption('mission-updated');
  await page.locator('.mission-task-entry').waitFor();
  assert.equal(await page.locator('.mission-task-entry').count(), 1);
  await capture('mission-updated-filter-1920');
  await updatedFilter.selectOption('all');
  const visibleTaskIds = await sidebar.locator('[data-task-id]').evaluateAll(nodes => nodes.map(node => node.getAttribute('data-task-id')));
  assert.equal(new Set(visibleTaskIds).size, visibleTaskIds.length, JSON.stringify(visibleTaskIds));
  const updatedRow = page.locator('.mission-task-entry').first();
  await updatedRow.getByRole('button', { name: '展项体验升级 · 桌面协作工作台', exact: true }).click();
  await page.getByRole('heading', { name: '展项体验升级 · 桌面协作工作台', exact: true }).waitFor();
  await page.waitForFunction(() => {
    const views = new Map(JSON.parse(localStorage.getItem('himind:mission:last-viewed') || '[]'));
    return views.get('fixture-history-workbench') >= Date.parse(window.workbenchFixture.missionUpdatedAt);
  });
  passed('Mission update filter records the viewed version and clears after opening its newer snapshot');
  const rows = sidebar.locator('.mission-task-entry');
  assert.equal(await rows.count(), 42);
  const missionIds = await page.evaluate(() => window.workbenchFixture.catalogMissionIds);
  assert.equal(new Set(missionIds).size, missionIds.length, JSON.stringify(missionIds));
  const historyBoxes = await rows.evaluateAll(entries => entries.map(row => ({
    height: row.getBoundingClientRect().height,
    meta: row.querySelector('.mission-list-meta').childElementCount,
    time: row.querySelector('time').textContent,
  })));
  assert.ok(historyBoxes.every(row => row.height <= 68 && row.meta === 2 && !/:\d\d:\d\d/.test(row.time)), JSON.stringify(historyBoxes));
  await capture('canceled-history-1920');
  await page.setViewportSize({ width: 360, height: 620 });
  await page.getByRole('heading', { name: '任务目标', exact: true }).waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await capture('canceled-history-360');
  await view('执行时间线').click();
  await page.getByRole('tabpanel', { name: '执行时间线' }).waitFor();
  passed('terminal history shows the objective and keeps an unsent draft readable without a composer; dated rows stay compact');

} catch (error) {
  report.failure = String(error);
  if (page) {
    await page.screenshot({ path: resolve(evidence, 'failure.png') });
    report.body = await page.locator('body').innerText();
  }
  throw error;
} finally {
  writeFileSync(resolve(evidence, 'report.json'), JSON.stringify(report, null, 2));
  await browser?.close();
  await server.close();
}
