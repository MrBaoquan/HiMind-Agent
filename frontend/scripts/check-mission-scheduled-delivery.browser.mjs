// Renders the production Mission detail with isolated command responses.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const frontend = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const evidence = process.env.MISSION_DELIVERY_EVIDENCE;
assert.ok(evidence, 'Set MISSION_DELIVERY_EVIDENCE to an external evidence directory');
fs.mkdirSync(evidence, { recursive: true });

const occurrenceId = 'schedule:delivery:1732026284';
const artifactSha = 'b'.repeat(64);
const artifactId = 'scheduled-diff-' + artifactSha;
const resultSha = 'e'.repeat(64);
const fixture = `
import React from 'react';
import { createRoot } from 'react-dom/client';
import { CollaborationTaskDetail } from '/src/pages/MissionTeamPanel';
import { agentApi } from '/src/services/agentApi';
import '/styles.css';

const scenario = new URLSearchParams(location.search).get('scenario');
const showRunStrip = scenario === 'global-run-strip';
const occurrenceId = ${JSON.stringify(occurrenceId)};
const artifactSha = ${JSON.stringify(artifactSha)};
const artifactId = ${JSON.stringify(artifactId)};
const resultSha = ${JSON.stringify(resultSha)};
const plan = 'a'.repeat(64);
const stamp = new Date().toISOString();
const mission = {
  schema_version: 'mission.v1', mission_id: 'mission_delivery_fixture', title: '改善扩展构建反馈',
  objective: '验证真实定时触发的任务交付视图', status: scenario === 'running-pending' ? 'active' : 'completed',
  workspace: { root: 'E:/host/candidate', permission_mode: 'workspace_write', adjustment_mode: 'confirm_changes',
    read_scope: [], write_scope: [] },
  acceptance_criteria: [], plan_revision: 1, plan_sha256: plan, plan_summary: '验证构建反馈',
  required_acceptance: [], proposed_tasks: [], budget: null, usage: null,
  handoff: { source_client: scenario === 'manual' ? 'codex' : 'scheduler-candidate', source_reference: occurrenceId },
  confirmation: null, tasks: [
    { spec: { id: 'implement', title: '改善扩展构建反馈', depends_on: [], read_paths: [], write_paths: [], acceptance_criteria: [],
        required_checks: [], execution: { executor: 'personal.codex', role_id: '', model: '', service_id: '' } },
      status: scenario === 'running-pending' ? 'awaiting_verification' : 'completed', verification_passed: scenario !== 'running-pending', evidence_refs: [] },
    { spec: { id: 'canceled', title: '已取消的备选任务', depends_on: [], read_paths: [], write_paths: [], acceptance_criteria: [],
        required_checks: [], execution: { executor: 'personal.codex', role_id: '', model: '', service_id: '' } },
      status: 'canceled', verification_passed: null, evidence_refs: [] },
  ], created_at: stamp, updated_at: stamp,
};
const delivery = {
  mission_id: mission.mission_id, occurrence_id: occurrenceId, schedule_id: 'schedule:delivery',
  project_id: 'delivery-project', occurrence_status: 'completed', result_state: 'available', result_sha256: resultSha,
  result_refs: {
    plan_sha256: plan, workspace_receipt_sha256: 'd'.repeat(64),
    checkpoint: { checkpoint_id: 'checkpoint-delivery', target_id: 'workspace-delivery', tree_digest: '8'.repeat(40), baseline_head: '9'.repeat(40) },
    checks: [{ task_id: 'implement', verified_by_task_id: 'review', verification_run_id: 'verify-1', recorded_verification_passed: true }],
    artifacts: [
      { kind: 'development_checkpoint', artifact_id: 'development-checkpoint', checkpoint_id: 'checkpoint-delivery', sha256: 'c'.repeat(64), size_bytes: 512 },
      { kind: 'scheduled_diff', artifact_id: artifactId, checkpoint_id: 'checkpoint-delivery', sha256: artifactSha, size_bytes: 1024 },
    ],
  },
  notification: { state: 'handed_off', status: 'candidate_ready', attempt_id: 'notification-1',
    channels_delivered: 1, channels_failed: 0, result_sha256: resultSha },
};
window.deliveryCalls = [];
window.artifactCalls = [];
agentApi.missionSnapshot = async () => ({ mission, events: [], cursor: 0 });
agentApi.missionScheduledDelivery = async (id) => {
  window.deliveryCalls.push(id);
  switch (scenario) {
    case 'read-only': return { ...delivery, notification: { state: 'published', status: 'read_only_ready',
      notification_id: 'scheduled-mission:' + occurrenceId + ':read_only_ready', result_sha256: resultSha },
      result_refs: {
      kind: 'read_only_check', plan_sha256: plan, artifacts: [],
      checks: [{ task_id: 'inspect', implementation_run_id: 'inspect-1',
        verified_by_task_id: 'inspect', verification_run_id: 'inspect-review-1',
        recorded_verification_passed: true }],
    } };
    case 'running-pending': return { ...delivery, occurrence_status: 'running', result_state: 'publication_pending', result_refs: null, result_sha256: null, notification: null };
    case 'pending': return { ...delivery, result_state: 'publication_pending', result_refs: null, result_sha256: null, notification: null };
    case 'unavailable': return { mission_id: mission.mission_id, occurrence_id: occurrenceId,
      project_id: 'delivery-project', result_state: 'unavailable', reason_code: 'store_unavailable' };
    case 'wrong-mission': return { ...delivery, mission_id: 'another-mission' };
    case 'wrong-occurrence': return { ...delivery, occurrence_id: 'another-occurrence' };
    case 'unknown-notification': return { ...delivery, notification: { state: 'uncertain', status: 'candidate_ready' } };
    case 'handoff-only': return { ...delivery, notification: { ...delivery.notification, channels_delivered: 0 } };
    case 'skipped-notification': return { ...delivery, result_state: 'unavailable', result_refs: null,
      occurrence_status: 'skipped', notification: { state: 'handed_off', status: 'skipped' } };
    case 'retry': if (window.deliveryCalls.length === 1) throw new Error('temporary read failure'); break;
  }
  return delivery;
};
agentApi.readMissionScheduledDeliveryArtifact = async (missionId, occurrenceId, artifactId) => {
  window.artifactCalls.push({ missionId, occurrenceId, artifactId });
  if (scenario === 'artifact-loading') await new Promise(resolve => { window.releaseArtifactRead = resolve; });
  if (scenario === 'artifact-read-error' && window.artifactCalls.length === 1) throw new Error('temporary artifact read failure');
  const requested = delivery.result_refs.artifacts.find(item => item.artifact_id === artifactId);
  const sha256 = scenario === 'wrong-artifact' && window.artifactCalls.length === 1 ? '0'.repeat(64) : requested.sha256;
  const patch = ['diff --git a/feedback.txt b/feedback.txt', '@@ -1 +1 @@', '-static progress', '+animated progress', '+' + 'longUnbrokenValue'.repeat(15)].join(String.fromCharCode(10));
  return { artifact_id: artifactId, sha256, text: requested.kind === 'scheduled_diff' ? patch : JSON.stringify(delivery.result_refs.checkpoint), truncated: requested.kind === 'scheduled_diff' };
};
function Fixture() {
  const [detailOpen, setDetailOpen] = React.useState(true);
  return (
  <div style={{ height: '100%', display: 'flex' }}>
    <aside aria-hidden="true" style={{ width: 64, flex: '0 0 64px' }} />
    <div className="main"><main className="main-content">
      {showRunStrip ? <button type="button" className="current-task-strip">
        <span aria-hidden="true" />
        <span><strong>执行等待中 工作流 · 交付核对</strong><small>执行回执待核对</small></span>
        <code>fixture-run</code>
        <span className="current-task-open-label">查看我的任务</span>
      </button> : null}
      {detailOpen ? <div className="task-center-page is-mission-workspace">
        <CollaborationTaskDetail missionId={mission.mission_id} onBack={() => setDetailOpen(false)} onRefresh={async () => {}} />
      </div> : <div className="task-center-page"><h1>我的任务</h1></div>}
    </main></div>
  </div>
  );
}
createRoot(document.getElementById('root')).render(<Fixture />);
`;

const virtual = resolve(frontend, '__mission-delivery-fixture.tsx').replaceAll('\\', '/');
const records = [];
const errors = [];
let server;
let browser;
try {
  server = await createServer({
    root: frontend,
    configFile: false,
    cacheDir: resolve(evidence, 'vite-cache'),
    plugins: [react(), {
      name: 'mission-delivery-fixture',
      resolveId(id) { if (id === '/__mission-delivery-fixture.tsx' || id === virtual) return virtual; },
      load(id) { if (id === virtual) return fixture; },
      configureServer(server) {
        server.middlewares.use('/__mission-delivery', async (_request, response) => {
          const html = await server.transformIndexHtml('/__mission-delivery',
            '<!doctype html><html lang="zh"><body><div id="root"></div><script type="module" src="/__mission-delivery-fixture.tsx"></script></body></html>');
          response.setHeader('Content-Type', 'text/html');
          response.end(html);
        });
      },
    }],
    server: { host: '127.0.0.1', port: 0 },
  });
  await server.listen();
  browser = await chromium.launch({ headless: true, channel: 'msedge' });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 }, reducedMotion: 'reduce' });
  page.on('pageerror', error => errors.push(String(error)));
  const url = 'http://127.0.0.1:' + server.httpServer.address().port + '/__mission-delivery/';
  const panel = page.getByRole('region', { name: '定时触发与发布' });
  const artifacts = panel.locator('.mission-published-artifacts');
  const manifest = artifacts.locator('.mission-published-artifact').nth(0);
  const diff = artifacts.locator('.mission-published-artifact').nth(1);
  const technical = panel.locator('.mission-scheduled-delivery-details');
  const open = async (scenario = '') => {
    await page.goto(url + '?scenario=' + scenario);
    const deliveryTab = page.getByRole('tab', { name: '交付', exact: true });
    if (await deliveryTab.getAttribute('aria-selected') !== 'true') {
      await deliveryTab.click();
    }
    await page.getByRole('tabpanel', { name: '交付' }).waitFor();
  };

  const auditArtifactInsets = async (artifact, width, state) => {
    const geometry = await artifact.evaluate(el => {
      const rect = node => {
        const box = node.getBoundingClientRect();
        return { left: box.left, right: box.right, height: box.height,
          client: node.clientWidth, scroll: node.scrollWidth };
      };
      return { action: rect(el.querySelector('button')), body: rect(el.querySelector('article')),
        parent: rect(el) };
    });
    records.push({ scenario: 'published artifact insets', width, state, geometry });
    const detail = JSON.stringify({ width, state, geometry });
    assert.ok(geometry.action.height >= 40, detail);
    assert.ok(Math.abs(geometry.action.left - geometry.body.left) <= 1, detail);
    for (const side of ['left', 'right']) {
      assert.ok(Math.abs(geometry.body[side] - geometry.parent[side]) <= 1, detail);
    }
    assert.ok(geometry.body.scroll <= geometry.body.client + 1, detail);
  };

  await open('global-run-strip');
  const runStrip = page.locator('.main-content > .current-task-strip');
  await runStrip.waitFor({ state: 'visible' });
  await page.setViewportSize({ width: 320, height: 680 });
  await runStrip.waitFor({ state: 'hidden' });
  const firstScreen = await panel.evaluate(element => {
    const main = element.closest('.mission-workspace-main');
    const cutoff = Math.min(main.getBoundingClientRect().bottom, window.innerHeight);
    return [...element.querySelectorAll('[role="status"], .mission-published-artifact > button')]
      .map(control => ({ text: control.textContent, bottom: control.getBoundingClientRect().bottom, cutoff }));
  });
  assert.equal(firstScreen.length, 3);
  assert.ok(firstScreen.every(control => control.bottom <= control.cutoff + 1), JSON.stringify(firstScreen));
  await page.getByRole('tab', { name: '协调对话', exact: true }).click();
  await runStrip.waitFor({ state: 'visible' });
  await page.getByRole('tab', { name: '交付', exact: true }).click();
  await runStrip.waitFor({ state: 'hidden' });
  await page.getByRole('button', { name: '返回任务列表', exact: true }).click();
  await runStrip.waitFor({ state: 'visible' });
  records.push({ scenario: 'narrow delivery first screen with unrelated run strip', firstScreen });

  await page.setViewportSize({ width: 420, height: 1000 });
  await open('read-only');
  await panel.getByRole('status').filter({ hasText: '执行完成 · 已发布' }).waitFor();
  await technical.locator('summary').click();
  await technical.getByText('inspect-review-1', { exact: true }).waitFor();
  await technical.getByText('已发布个人微信通知 · 只读检查已完成', { exact: true }).waitFor();
  await technical.getByText('scheduled-mission:' + occurrenceId + ':read_only_ready', { exact: true }).waitFor();
  await technical.getByText('已关联本次发布结果', { exact: true }).waitFor();
  assert.equal(await technical.getByText('通道报告送达', { exact: false }).count(), 0);
  assert.equal(await technical.getByText('检查点', { exact: true }).count(), 0);
  assert.equal(await artifacts.count(), 0);
  assert.deepEqual(await page.evaluate(() => window.artifactCalls), []);
  const readOnlyGeometry = await panel.evaluate(element => ({
    width: element.clientWidth, scrollWidth: element.scrollWidth,
  }));
  assert.ok(readOnlyGeometry.scrollWidth <= readOnlyGeometry.width + 1);
  await panel.screenshot({ path: resolve(evidence, 'read-only-420.png') });
  records.push({ scenario: 'read-only publication with review evidence', geometry: readOnlyGeometry });

  for (const width of [1440, 1024, 768, 420, 360, 320]) {
    await page.setViewportSize({ width, height: 1000 });
    await open();
    await panel.getByRole('status').filter({ hasText: '执行完成 · 已发布' }).waitFor();
    await manifest.getByRole('button', { name: '查看检查点产物', exact: true }).waitFor();
    await diff.getByRole('button', { name: '查看已发布差异（Diff）', exact: true }).waitFor();
    assert.equal(await technical.getAttribute('open'), null);
    assert.equal(await technical.getByText(occurrenceId, { exact: true }).isVisible(), false);
    assert.deepEqual(await page.evaluate(() => window.artifactCalls), []);
    const firstView = await panel.evaluate(el => {
      const top = node => node.getBoundingClientRect().top;
      return [top(el.querySelector('.mission-delivery-verdict')), top(el.querySelector('[role="status"]')),
        top(el.querySelector('.mission-published-artifacts')), top(el.querySelector('.mission-scheduled-delivery-details'))];
    });
    assert.ok(firstView.slice(1).every((value, index) => firstView[index] < value), JSON.stringify(firstView));
    assert.match(await panel.locator('.mission-delivery-verdict').innerText(), /1\/1 组已通过/);
    await panel.getByRole('heading').scrollIntoViewIfNeeded();
    await page.screenshot({ path: resolve(evidence, 'published-' + width + '.png') });
    await manifest.getByRole('button', { name: '查看检查点产物', exact: true }).click();
    await manifest.locator('pre').waitFor();
    await diff.getByRole('button', { name: '查看已发布差异（Diff）', exact: true }).press('Enter');
    await diff.locator('pre').waitFor();
    await diff.getByRole('button', { name: '收起已发布差异（Diff）', exact: true }).press('Enter');
    assert.equal(await diff.locator('pre').count(), 0);
    await diff.getByRole('button', { name: '查看已发布差异（Diff）', exact: true }).press('Enter');
    await diff.locator('pre').waitFor();
    await technical.locator('summary').press('Enter');
    assert.ok(await technical.getByText(occurrenceId, { exact: true }).isVisible());
    assert.ok(await technical.getByText('mission_delivery_fixture', { exact: true }).isVisible());
    assert.ok(await technical.getByText('通道报告送达 1 个，失败 0 个', { exact: true }).isVisible());
    assert.ok(await technical.getByText('checkpoint-delivery', { exact: true }).isVisible());
    assert.ok(await technical.getByText(artifactSha, { exact: true }).isVisible());
    await auditArtifactInsets(manifest, width, 'checkpoint-loaded');
    await auditArtifactInsets(diff, width, 'diff-loaded');
    assert.match(await diff.locator('pre').textContent(), /\+animated progress/);
    assert.ok(await diff.getByText('这里只预览产物的开头。', { exact: true }).isVisible());
    assert.deepEqual(await page.evaluate(() => window.artifactCalls), ['development-checkpoint', artifactId].map(
      artifactId => ({ missionId: 'mission_delivery_fixture', occurrenceId, artifactId })));
    const geometry = await panel.evaluate(el => {
      const rect = node => {
        const box = node.getBoundingClientRect();
        return { tag: node.tagName, left: box.left, right: box.right, width: box.width, client: node.clientWidth, scroll: node.scrollWidth };
      };
      return { panel: rect(el), contents: [...el.querySelectorAll('dl,dd,details,summary,article,pre,button')].map(rect) };
    });
    assert.ok(geometry.panel.right <= width + 1 && geometry.panel.left >= 0, JSON.stringify({ width, geometry }));
    for (const node of geometry.contents) {
      assert.ok(node.left >= geometry.panel.left - 1 && node.right <= geometry.panel.right + 1, JSON.stringify({ width, node }));
      assert.ok(node.scroll <= node.client + 1, JSON.stringify({ width, node }));
    }
    await diff.locator('pre').evaluate(node => node.scrollIntoView({ block: 'end' }));
    await page.screenshot({ path: resolve(evidence, 'diff-' + width + '.png') });
    records.push({ scenario: 'published and expanded by keyboard', width, geometry });
  }

  for (const width of [1440, 1024, 768, 420, 360, 320]) {
    await page.setViewportSize({ width, height: 1000 });
    await open('artifact-loading');
    await diff.getByRole('button', { name: '查看已发布差异（Diff）' }).click();
    await diff.getByRole('button', { name: '正在读取产物', exact: true }).waitFor();
    await page.waitForFunction(() => typeof window.releaseArtifactRead === 'function');
    assert.equal(await diff.getByRole('button', { name: '正在读取产物', exact: true }).isDisabled(), true);
    await auditArtifactInsets(diff, width, 'loading');
    if ([1440, 320].includes(width)) await page.screenshot({ path: resolve(evidence, 'artifact-loading-' + width + '.png') });
    await page.evaluate(() => window.releaseArtifactRead());
    await diff.locator('pre').waitFor();
    await open('artifact-read-error');
    await diff.getByRole('button', { name: '查看已发布差异（Diff）' }).click();
    await diff.getByRole('alert').filter({ hasText: 'temporary artifact read failure' }).waitFor();
    await auditArtifactInsets(diff, width, 'read-error');
    if ([1440, 320].includes(width)) await page.screenshot({ path: resolve(evidence, 'artifact-error-' + width + '.png') });
    await diff.getByRole('button', { name: '重试读取产物' }).click();
    await diff.locator('pre').waitFor();
    assert.equal(await diff.getByRole('alert').count(), 0);
    await auditArtifactInsets(diff, width, 'retry-loaded');
    assert.equal(await page.evaluate(() => window.artifactCalls.length), 2);
  }

  for (const [width, height] of [[1440, 900], [320, 680]]) {
    await page.setViewportSize({ width, height });
    await open('pending');
    const pending = panel.getByText('执行完成 · 等待发布', { exact: true });
    await pending.waitFor();
    assert.equal(await technical.getAttribute('open'), null);
    assert.equal(await artifacts.count(), 0);
    assert.ok(await page.getByRole('heading', { name: '交付结果与验收', exact: true }).isVisible());
    const box = await pending.boundingBox();
    assert.ok(box && box.x >= 0 && box.x + box.width <= width + 1 && box.y >= 0 && box.y + box.height <= height + 1);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
    await page.screenshot({ path: resolve(evidence, `pending-${width}x${height}.png`) });
    records.push({ scenario: 'Mission complete with publication pending', width, height, box });
  }
  await open('running-pending');
  await panel.getByText(/ · 等待发布$/).waitFor();
  assert.match(await panel.locator('.mission-delivery-verdict').innerText(), /0\/1 组已通过 · 1 项待验收/);
  assert.equal(await panel.getByText('执行完成 · 等待发布', { exact: true }).count(), 0);
  assert.equal(await artifacts.count(), 0);
  records.push({ scenario: 'Mission in progress with publication pending' });
  await open('unavailable');
  await panel.getByText('执行完成 · 无可用发布结果', { exact: true }).waitFor();
  await technical.locator('summary').press('Enter');
  assert.ok(await panel.getByText('状态待核对', { exact: true }).isVisible());
  assert.equal(await artifacts.count(), 0);
  records.push({ scenario: 'unavailable record without projected occurrence status' });
  for (const scenario of ['wrong-mission', 'wrong-occurrence']) {
    await open(scenario);
    await panel.getByRole('alert').filter({ hasText: '未找到与当前任务匹配的定时触发记录' }).waitFor();
    assert.equal(await artifacts.count(), 0);
    records.push({ scenario });
  }
  await open('manual');
  assert.equal(await panel.count(), 0);
  assert.deepEqual(await page.evaluate(() => window.deliveryCalls), []);
  records.push({ scenario: 'manual Mission skips scheduled delivery' });
  await open('unknown-notification');
  await technical.locator('summary').press('Enter');
  await panel.getByText('与本次发布结果的关联未确认', { exact: true }).waitFor();
  assert.equal(await panel.getByText('已关联本次发布结果', { exact: true }).count(), 0);
  records.push({ scenario: 'legacy notification has no result binding' });
  await open('handoff-only');
  await technical.locator('summary').press('Enter');
  await panel.getByText('尚无送达回执', { exact: true }).waitFor();
  assert.equal(await panel.getByText('通道报告送达', { exact: false }).count(), 0);
  records.push({ scenario: 'handoff is distinct from delivery' });
  await open('skipped-notification');
  await technical.locator('summary').press('Enter');
  await panel.getByText('已交给通知通道 · 本次触发已跳过', { exact: true }).waitFor();
  assert.equal(await artifacts.count(), 0);
  records.push({ scenario: 'skipped occurrence and notification' });
  await page.goto(url + '?scenario=retry');
  const overview = page.getByRole('tabpanel', { name: '总览', exact: true });
  await overview.getByRole('button', { name: '重新读取定时交付' }).waitFor();
  await panel.getByRole('button', { name: '重新读取定时交付' }).click();
  await panel.getByText('执行完成 · 已发布', { exact: true }).waitFor();
  await page.getByRole('tab', { name: '交付', exact: true }).click();
  await panel.getByText('执行完成 · 已发布', { exact: true }).waitFor();
  records.push({ scenario: 'delivery read retry' });
  await open('wrong-artifact');
  await diff.getByRole('button', { name: '查看已发布差异（Diff）' }).press('Enter');
  await diff.getByRole('alert').filter({ hasText: '产物与已发布引用不匹配' }).waitFor();
  assert.equal(await diff.locator('pre').count(), 0);
  await diff.getByRole('button', { name: '重试读取产物' }).press('Enter');
  await diff.locator('pre').waitFor();
  records.push({ scenario: 'artifact identity rejection and retry' });

  assert.deepEqual(errors, []);
  fs.writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({
    status: 'passed', layer: 'isolated production component browser', installed_e2e: false,
    browser: browser.version(), records, errors,
  }, null, 2));
  console.log(JSON.stringify({ status: 'passed', total: records.length, evidence }));
} catch (error) {
  fs.writeFileSync(resolve(evidence, 'result.json'), JSON.stringify({ status: 'failed', records, errors, error: String(error), stack: error.stack }, null, 2));
  throw error;
} finally {
  await browser?.close();
  await server?.close();
}
