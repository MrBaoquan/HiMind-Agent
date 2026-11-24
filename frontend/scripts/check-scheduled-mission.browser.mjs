import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.SCHEDULE_EVIDENCE || resolve(root, '../target/scheduled-mission-browser');
mkdirSync(evidence, { recursive: true });
const server = await createServer({
  root, cacheDir: resolve(evidence, 'vite-cache'), configFile: false,
  plugins: [react(), { name: 'schedule-fixture', configureServer(vite) {
    vite.middlewares.use('/__schedule', async (_request, response) => {
      response.setHeader('Content-Type', 'text/html');
      response.end(await vite.transformIndexHtml('/__schedule', '<!doctype html><html lang="zh"><head><link rel="icon" href="data:," /></head><body><div id="root"></div><script type="module" src="/scripts/fixtures/scheduled-mission.tsx"></script></body></html>'));
    });
  } }], server: { host: '127.0.0.1', port: 0 },
});
await server.listen();
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
const errors = [];
const checks = [];
async function create(page) {
  await page.getByRole('button', { name: '新建定时计划', exact: true }).click();
  await page.getByRole('combobox', { name: '目标类型' }).selectOption('mission');
}
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  const url = `http://127.0.0.1:${server.httpServer.address().port}/__schedule`;
  await page.goto(`${url}?registry-error&trigger-error`);
  await create(page);
  await page.getByText(/无法读取工作区登记。/).waitFor();
  await page.getByRole('button', { name: '重试', exact: true }).click();
  await page.getByRole('combobox', { name: '项目', exact: true }).selectOption('project');
  await page.getByRole('combobox', { name: '工作区', exact: true }).selectOption('workspace');
  await page.getByRole('button', { name: '保存定时计划', exact: true }).click();
  await page.getByText('请输入任务标题', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => document.activeElement.id), 'schedule-mission-title');
  await page.getByRole('textbox', { name: /^计划名称/ }).fill('扩展构建反馈优化');
  await page.getByRole('textbox', { name: '任务标题', exact: true }).fill('优化扩展构建动画反馈');
  await page.getByRole('textbox', { name: '任务需求', exact: true }).fill('优化构建时卡顿与静态 spinner，提供真实动态动画。');
  await page.getByRole('textbox', { name: '验收标准（可选，每行一项）' }).fill('真实构建时动画持续变化\n失败时可重试');
  await page.getByRole('button', { name: '保存定时计划', exact: true }).click();
  await page.getByRole('button', { name: '立即创建任务', exact: true }).waitFor();
  await page.getByText('还没有触发记录。可以现在创建一次协作任务。', { exact: true }).waitFor();
  const saved = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-plans'))[0]);
  assert.equal(saved.input.approval_policy, 'human_confirm');
  assert.equal(saved.input.project_id, 'project');
  assert.equal(saved.target_id, 'workspace');
  assert.deepEqual(saved.input.acceptance_criteria, ['真实构建时动画持续变化', '失败时可重试']);
  checks.push('registered scope and human confirmation saved; validation focus; empty history');
  await page.getByRole('button', { name: '立即创建任务', exact: true }).click();
  await page.getByText('连接中断，请重试', { exact: true }).waitFor();
  await page.getByRole('button', { name: '立即创建任务', exact: true }).click();
  await page.getByRole('button', { name: '查看协作任务', exact: true }).waitFor();
  const requests = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-requests')));
  assert.equal(requests.length, 2);
  assert.equal(requests[0], requests[1]);
  await page.getByRole('button', { name: '查看协作任务', exact: true }).click();
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-mission')), 'mission-fixture');
  assert.equal(await page.getByText('待指派', { exact: true }).count(), 1);
  const geometry = await page.evaluate(() => ({
    overflow: document.documentElement.scrollWidth > innerWidth,
    actions: [...document.querySelectorAll('.workflow-detail-actions button')].map(element => {
      const rect = element.getBoundingClientRect();
      return { text: element.textContent, width: rect.width, height: rect.height };
    }),
  }));
  assert.equal(geometry.overflow, false);
  assert.ok(geometry.actions.every(action => action.width >= 24 && action.height >= 24));
  await page.screenshot({ path: resolve(evidence, 'history.png'), fullPage: true });
  checks.push('same request retried after disconnect; live task status and deep link; measured controls');
  await page.goto(`${url}?empty`);
  await create(page);
  await page.getByText(/还没有登记项目。/).waitFor();
  await page.getByRole('button', { name: '管理项目和工作区', exact: true }).click();
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-workspaces')), 'opened');
  checks.push('empty project registry links to management');
  await page.goto(`${url}?store-error`);
  await page.getByText('定时计划文件损坏，调度已暂停。', { exact: true }).waitFor();
  assert.equal(await page.getByText('还没有定时计划', { exact: true }).count(), 0);
  checks.push('schedule read error exposes paused scheduling');
  await page.goto(`${url}?auth-template&overlap`);
  await page.getByText('本次已跳过', {exact:true}).waitFor();
  await page.getByText('同一源工作区的计划仍在生成代码候选，本次已跳过；下次按计划重试', {exact:true}).waitFor();
  await page.getByRole('button', { name: '设置自动代码候选', exact: true }).click();
  await page.getByRole('combobox', { name: '任务模板', exact: true }).selectOption('confirmed-template');
  await page.getByRole('textbox', { name: '候选改动范围（每行一项）' }).fill('frontend/src');
  await page.getByText('总时限包含冻结、规划、执行和复核。', {exact:true}).waitFor();
  await page.getByRole('button', { name: '提交预授权审批', exact: true }).click();
  await page.getByText('等待本人审批', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: '启用此预授权', exact: true }).count(), 0);
  const contract = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-authorization-request')));
  assert.equal(contract.template_mission_id, 'confirmed-template');
  assert.deepEqual(contract.write_paths, ['frontend/src']);
  assert.equal(contract.budget.max_repair_attempts, 0);
  assert.equal(Object.hasOwn(contract.budget, 'max_cost'), false, 'request must match the gateway budget schema');
  writeFileSync(resolve(evidence, 'authorization-request.json'), JSON.stringify(contract, null, 2) + '\n');
  await page.getByRole('button', { name: '打开审批中心', exact: true }).click();
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-approvals-opened')), 'true');
  // Explicit fixture decision simulates a person in the separate global queue.
  await page.evaluate(() => window.fixtureApproval());
  await page.getByRole('button', { name: '启用此预授权', exact: true }).click();
  await page.getByRole('button', { name: '立即生成候选', exact: true }).waitFor();
  await page.getByText('预授权生成候选，人工应用', { exact: true }).waitFor();
  await page.getByRole('button', { name: '撤销预授权', exact: true }).click();
  await page.getByText('已撤销', { exact: true }).waitFor();
  const authGeometry = await page.evaluate(() => ({ overflow: document.documentElement.scrollWidth > innerWidth, panelWidth: document.querySelector('.schedule-authorization').getBoundingClientRect().width }));
  assert.equal(authGeometry.overflow, false);
  assert.ok(authGeometry.panelWidth >= 400);
  await page.screenshot({ path: resolve(evidence, 'authorization.png'), fullPage: true });
  checks.push('candidate policy uses confirmed template; pending cannot enable; separate user approval then enable/revoke; no horizontal overflow');
  await page.goto(`${url}?auth-template&template-history`);
  await page.getByText('待指派', { exact: true }).first().waitFor();
  await page.evaluate(() => sessionStorage.removeItem('fixture-authorization-request'));
  await page.evaluate(() => { window.fixtureHistory.initialFailures = 1; });
  await page.getByRole('button', { name: '设置自动代码候选', exact: true }).click();
  const panel = page.getByRole('region', { name: '自动代码候选' });
  const template = panel.getByRole('combobox', { name: '任务模板', exact: true });
  await panel.getByRole('alert').filter({ hasText: '无法读取任务模板，请重试。' }).waitFor();
  assert.equal(await panel.getByRole('button', { name: '提交预授权审批', exact: true }).isDisabled(), true);
  const retryHistory = panel.getByRole('button', { name: '重试读取模板', exact: true });
  await retryHistory.press('Enter');
  await template.locator('option[value="unconfirmed-template"]').waitFor({ state: 'attached' });
  await template.and(page.locator(':focus')).waitFor();
  assert.equal(await template.inputValue(), '', 'template choice must be explicit');
  assert.equal(await template.locator('option[value="unconfirmed-template"]').count(), 1, 'repeat occurrences must not duplicate a task');
  assert.equal(await template.locator('option[value="unavailable-template"]').count(), 0);
  await panel.getByText('请选择已确认团队和计划的任务，提交时会再次核对。', { exact: true }).waitFor();
  await template.selectOption('unconfirmed-template');
  await panel.getByRole('textbox', { name: '候选改动范围（每行一项）' }).fill('frontend/src');
  await panel.getByRole('button', { name: '提交预授权审批', exact: true }).click();
  await panel.getByRole('alert').filter({ hasText: '任务尚未确认团队和计划' }).waitFor();
  assert.match(await template.evaluate(element => element.getAttribute('aria-describedby')?.split(' ').map(id => document.getElementById(id)?.textContent).join(' ')), /任务尚未确认团队和计划/);
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-authorization-request')), null, 'unconfirmed task must not create an authorization');
  await page.evaluate(() => { window.fixtureHistory.olderFailures = 1; });
  await panel.getByRole('button', { name: '查看更早的任务', exact: true }).press('Enter');
  await panel.getByRole('alert').filter({ hasText: '无法读取更早的任务模板，请重试。' }).waitFor();
  await retryHistory.and(page.locator(':focus')).waitFor();
  assert.equal(await template.inputValue(), 'unconfirmed-template', 'pagination errors preserve the existing selection');
  await retryHistory.press('Enter');
  await template.locator('option[value="confirmed-template"]').waitFor({ state: 'attached' });
  await template.and(page.locator(':focus')).waitFor();
  assert.equal(await template.locator('option[value="unconfirmed-template"]').count(), 1);
  assert.equal(await template.inputValue(), 'unconfirmed-template', 'older records must not replace the selected template');
  assert.equal(await panel.getByRole('button', { name: '查看更早的任务', exact: true }).count(), 0);
  await template.selectOption('confirmed-template');
  await panel.getByRole('button', { name: '提交预授权审批', exact: true }).click();
  await panel.getByText('等待本人审批', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-authorization-request')).template_mission_id), 'confirmed-template');
  await page.setViewportSize({ width: 1024, height: 768 });
  const templateGeometry = await panel.evaluate(element => ({
    overflow: document.documentElement.scrollWidth > innerWidth,
    buttons: [...element.querySelectorAll('button')].map(button => { const rect = button.getBoundingClientRect(); return { width: rect.width, height: rect.height }; }),
  }));
  assert.equal(templateGeometry.overflow, false);
  assert.ok(templateGeometry.buttons.every(button => button.width >= 24 && button.height >= 24));
  await page.screenshot({ path: resolve(evidence, 'template-history-compact.png'), fullPage: true });
  checks.push('template labels do not claim confirmation; initial/pagination failure retries; older template selection, deduplication, unavailable records, preserved selection and backend rejection');
  await page.evaluate(() => { window.fixtureHistory.revokeFailures = 1; });
  await panel.getByRole('button', { name: '撤销预授权', exact: true }).click();
  const revokeError = panel.getByRole('alert').filter({ hasText: '无法撤销预授权。' });
  await revokeError.waitFor();
  await panel.getByRole('button', { name: '新建预授权合同', exact: true }).click();
  await template.selectOption('unconfirmed-template');
  await revokeError.waitFor();
  checks.push('keyboard focus returns after retry and last page; template errors are described by the selector and do not clear contract action errors');
  assert.deepEqual(errors, []);
  writeFileSync(resolve(evidence, 'checks.json'), JSON.stringify({ checks, geometry, templateGeometry, errors, note: 'Browser fixture only; production acceptance still required.' }, null, 2));
  console.log(JSON.stringify({ checks, evidence }));
} catch (error) {
  const page = browser.contexts()[0]?.pages()[0];
  if (page) {
    await page.screenshot({ path: resolve(evidence, 'failure.png'), fullPage: true });
    writeFileSync(resolve(evidence, 'failure.txt'), JSON.stringify({ error: String(error), errors, text: await page.locator('body').innerText() }, null, 2));
  }
  throw error;
} finally {
  await browser.close();
  await server.close();
}
