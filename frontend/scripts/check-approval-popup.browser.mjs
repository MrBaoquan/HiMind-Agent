import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { chromium } from 'playwright';
import { createRuntime, workspace } from './remediation/service-ui-runtime.mjs';

const runtime = createRuntime('approval-popup');
const browser = await chromium.launch({ channel: 'msedge' });
const page = await browser.newPage({ viewport: { width: 390, height: 280 }, reducedMotion: 'reduce' });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
await page.addInitScript(() => {
  const long = 'C:/fixture/' + 'long_directory_without_breaks'.repeat(35);
  window.approvalFixture = {
    mode: 'error',
    request: { id: 'approval-123', title: '审批长标题'.repeat(36), description: long },
    calls: [],
  };
  window.__TAURI_INTERNALS__ = { invoke: async (name, args) => {
    const state = window.approvalFixture;
    if (name === 'get_pending_approvals') {
      if (state.mode === 'error') throw Error('fixture read failure');
      if (state.mode === 'empty') return [];
      if (state.mode === 'malformed') return [null, { title: '缺少请求标识' }];
      return [{ ...state.request }, { id: 'approval-456' }];
    }
    if (name === 'respond_approval') {
      state.calls.push(args);
      throw '未提交审批，原因：' + long;
    }
    throw Error('Unexpected fixture command ' + name);
  }};
});

try {
  await page.goto(pathToFileURL(resolve(workspace, 'frontend/public/approval-popup.html')).href);
  const retry = page.getByRole('button', { name: '重试', exact: true });
  await retry.waitFor();
  await page.getByRole('status').getByText(/暂时无法读取审批状态/).waitFor();
  assert.equal(await page.getByText('没有待处理的审批').count(), 0);
  await page.screenshot({ path: resolve(runtime.directory, 'read-failure.png') });
  await page.evaluate(() => { window.approvalFixture.mode = 'empty'; });
  if (await retry.isVisible()) await retry.click();
  await page.getByText('没有待处理的审批').waitFor();
  assert.equal(await retry.isVisible(), false);
  await page.evaluate(() => { window.approvalFixture.mode = 'malformed'; });
  await page.getByText(/审批状态返回异常/).waitFor();
  await page.evaluate(() => { window.approvalFixture.mode = 'records'; });
  if (await retry.isVisible()) await retry.click();
  await page.getByText('审批时限待核对').waitFor();
  await page.getByText('1 / 2', { exact: true }).waitFor();
  await page.getByRole('heading', { name: '审批长标题'.repeat(36), exact: true }).waitFor();
  await page.getByText('展开完整说明', { exact: true }).click();
  await page.getByLabel('完整审批说明', { exact: true }).focus();
  await page.evaluate(() => { window.approvalFixture.request.timeout_seconds = 0; });
  await page.getByText('等待人工决定', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('aria-label')), '完整审批说明');
  await page.evaluate(() => {
    window.approvalFixture.request.timeout_seconds = 60;
    window.approvalFixture.request.remaining_seconds = 1;
  });
  await page.getByText('剩余 1 秒').waitFor();
  const deny = page.getByRole('button', { name: '拒绝', exact: true });
  await deny.click();
  await page.getByRole('alert').getByText(/未提交审批/).waitFor();
  await page.waitForTimeout(1200);
  assert.equal(await page.getByRole('alert').getByText(/未提交审批/).isVisible(), true);
  assert.deepEqual(await page.evaluate(() => window.approvalFixture.calls), [{ id: 'approval-123', approved: false }]);
  const geometry = await page.locator('.notice').evaluate(node => {
    const body = node.querySelector('.notice-body');
    const footer = node.querySelector('.actions').getBoundingClientRect();
    return { client: body.clientWidth, scroll: body.scrollWidth, footerBottom: footer.bottom, height: innerHeight };
  });
  assert.ok(geometry.scroll <= geometry.client + 1 && geometry.footerBottom <= geometry.height, JSON.stringify(geometry));
  assert.deepEqual(errors, []);
  await page.screenshot({ path: resolve(runtime.directory, 'long-description-and-action-failure.png') });
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify({ passed: true, geometry, errors }, null, 2));
  console.log(JSON.stringify({ passed: true, cases: 8, evidence: runtime.directory }));
} finally {
  await browser.close();
}
